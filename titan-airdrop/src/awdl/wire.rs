//! AWDL's frames as OWL reads and writes them (its rx.c, tx.c): radiotap, the 802.11 header,
//! action frames (PSF, MIF) with their TLVs, and data frames (LLC/SNAP with Apple's OUI, AWDL's
//! data header, the packet; or an A-MSDU of them), to and from Ethernet frames for awdl0.

use super::{Addr, SEQ_LEN, State, addr, chan_num, enc_size, le16, le32};

pub const BSSID: Addr = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];
const OUI: [u8; 3] = [0x00, 0x17, 0xf2];
const VENDOR_SPECIFIC: u8 = 127;
const AWDL_TYPE: u8 = 8;
const VERSION_COMPAT: u8 = 0x10;
pub const PSF: u8 = 0;
pub const MIF: u8 = 3;
const LLC: [u8; 8] = [0xaa, 0xaa, 0x03, 0x00, 0x17, 0xf2, 0x08, 0x00];
const ETH_P_IPV6: u16 = 0x86dd;

const FC_ACTION: u16 = 0x00d0;
const FC_DATA: u16 = 0x0008;
const FC_QOS_DATA: u16 = 0x0088;
const QOS_A_MSDU: u16 = 0x0080;

// TLVs
const T_SYNC: u8 = 4;
const T_ELECTION: u8 = 5;
const T_SERVICE: u8 = 6;
const T_HT: u8 = 7;
const T_DATA_PATH: u8 = 12;
const T_ARPA: u8 = 16;
const T_CHANSEQ: u8 = 18;
const T_VERSION: u8 = 21;
const T_ELECTION_V2: u8 = 24;

/// why a frame wasn't taken; `Ignore*` are normal, the rest worth counting
#[derive(Debug, PartialEq)]
pub enum Rx {
    Ok,
    Ignore,
    IgnorePeer,
    IgnoreRssi,
    IgnoreCrc,
    IgnoreSelf,
    TooShort,
    Format,
    Type,
}

impl Rx {
    pub fn is_error(&self) -> bool {
        matches!(self, Rx::TooShort | Rx::Format | Rx::Type)
    }
}

// ---- radiotap ----

/// the radiotap header: its length, the flags and the signal (dBm) when present
pub fn radiotap(f: &[u8]) -> Option<(usize, u8, Option<i8>)> {
    if f.len() < 8 || f[0] != 0 {
        return None;
    }
    let len = u16::from_le_bytes([f[2], f[3]]) as usize;
    if len > f.len() {
        return None;
    }
    let present = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
    // further present words follow while bit 31 is set
    let mut off = 8;
    let mut p = present;
    while p & 0x8000_0000 != 0 {
        if off + 4 > len {
            return None;
        }
        p = u32::from_le_bytes([f[off], f[off + 1], f[off + 2], f[off + 3]]);
        off += 4;
    }
    // the first fields: TSFT (8, align 8), flags (1), rate (1), channel (4, align 2), FHSS (2),
    // antenna signal (1)
    let (mut flags, mut signal) = (0u8, None);
    for (bit, size, align) in [(0, 8, 8), (1, 1, 1), (2, 1, 1), (3, 4, 2), (4, 2, 1), (5, 1, 1)] {
        if present & (1 << bit) == 0 {
            continue;
        }
        off = off.div_ceil(align) * align;
        if off + size > len {
            return None;
        }
        match bit {
            1 => flags = f[off],
            5 => signal = Some(f[off] as i8),
            _ => {}
        }
        off += size;
    }
    Some((len, flags, signal))
}

// ---- receiving ----

/// a frame from the radio: what it did to the state, and the Ethernet frames for awdl0
pub fn rx(f: &[u8], st: &mut State, now: u64, out: &mut Vec<Vec<u8>>) -> Rx {
    let tsft = now.saturating_sub(st.rx_delay_us);
    let Some((rt_len, flags, signal)) = radiotap(f) else { return Rx::Format };
    let mut f = &f[rt_len..];
    if flags & 0x40 != 0 {
        return Rx::IgnoreCrc;
    }
    if flags & 0x10 != 0 {
        if f.len() < 4 {
            return Rx::TooShort;
        }
        f = &f[..f.len() - 4];
    }
    if f.len() < 24 {
        return Rx::TooShort;
    }
    let fc = u16::from_le_bytes([f[0], f[1]]);
    let to: Addr = f[4..10].try_into().unwrap();
    let from: Addr = f[10..16].try_into().unwrap();
    if from == st.self_address {
        return Rx::IgnoreSelf;
    }
    let body = &f[24..];
    match fc & 0x00fc {
        FC_ACTION => rx_action(body, signal.unwrap_or(0), tsft, from, st),
        FC_QOS_DATA => {
            if body.len() < 2 {
                return Rx::TooShort;
            }
            let qos = u16::from_le_bytes([body[0], body[1]]);
            if qos & QOS_A_MSDU != 0 {
                rx_amsdu(&body[2..], st, now, out)
            } else {
                rx_data(&body[2..], from, to, st, out)
            }
        }
        FC_DATA => rx_data(body, from, to, st, out),
        _ => Rx::Type,
    }
}

fn rx_action(mut f: &[u8], rssi: i8, now: u64, src: Addr, st: &mut State) -> Rx {
    if f.len() < 16 {
        return Rx::Ignore;
    }
    let sub = f[6];
    if f[0] != VENDOR_SPECIFIC || f[1..4] != OUI || f[4] != AWDL_TYPE || f[5] != VERSION_COMPAT || (sub != PSF && sub != MIF) {
        return Rx::Ignore; // not AWDL's (a block ACK, say)
    }
    f = &f[16..];
    if !st.rssi_ok(&src, rssi) {
        return Rx::IgnoreRssi;
    }
    st.stats.rx_action += 1;
    st.peer_add(src, now);
    while f.len() >= 3 {
        let ty = f[0];
        let len = u16::from_le_bytes([f[1], f[2]]) as usize;
        let Some(val) = f.get(3..3 + len) else { break };
        if tlv(st, src, ty, val, now).is_err() {
            return Rx::Format;
        }
        f = &f[3 + len..];
    }
    // Macs end their PSF and MIF with 2 zero bytes, too short for a TLV: padding
    if !f.is_empty() && f.len() < 3 && f.iter().all(|b| *b == 0) {
        f = &[];
    }
    if !f.is_empty() {
        return Rx::Format;
    }
    if sub == MIF
        && let Some(p) = st.peers.get_mut(&src)
    {
        p.sent_mif = true;
    }
    st.peer_add(src, now);
    Rx::Ok
}

/// one TLV; Err when it is too short for what it says
fn tlv(st: &mut State, src: Addr, ty: u8, v: &[u8], now: u64) -> Result<(), ()> {
    match ty {
        T_SYNC => st.on_sync_params(src, v, now).map(|_| ()),
        T_CHANSEQ => st.on_chanseq(src, v),
        T_ELECTION => {
            let Some(p) = st.peers.get_mut(&src) else { return Ok(()) };
            if p.supports_v2 {
                return Ok(());
            }
            p.election.height = *v.get(3).ok_or(())? as u32;
            p.election.master_addr = addr(v, 5)?;
            p.election.master_metric = le32(v, 11)?;
            p.election.self_metric = le32(v, 15)?;
            Ok(())
        }
        T_ELECTION_V2 => {
            let Some(p) = st.peers.get_mut(&src) else { return Ok(()) };
            p.election.height = le32(v, 16)?;
            p.election.master_addr = addr(v, 0)?;
            p.election.sync_addr = addr(v, 6)?;
            p.election.master_counter = le32(v, 12)?;
            p.election.master_metric = le32(v, 20)?;
            p.election.self_metric = le32(v, 24)?;
            p.election.self_counter = le32(v, 36)?;
            p.supports_v2 = true;
            Ok(())
        }
        T_ARPA => {
            let n = (*v.get(1).ok_or(())? as usize).min(64);
            let name = v.get(2..2 + n).ok_or(())?;
            if let Some(p) = st.peers.get_mut(&src) {
                p.name = String::from_utf8_lossy(name).to_string();
            }
            Ok(())
        }
        T_DATA_PATH => {
            // only checked for length, as OWL reads it
            let flags = le16(v, 0)?;
            let mut off = 2;
            for (bit, size) in [(0x0100, 3), (0x0200, 2), (0x0001, 8), (0x0002, 6), (0x0004, 6)] {
                if flags & bit != 0 {
                    v.get(off..off + size).ok_or(())?;
                    off += size;
                }
            }
            Ok(())
        }
        T_VERSION => {
            let (ver, class) = (*v.first().ok_or(())?, *v.get(1).ok_or(())?);
            if let Some(p) = st.peers.get_mut(&src) {
                p.version = ver;
                p.devclass = class;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn rx_data(f: &[u8], src: Addr, dst: Addr, st: &mut State, out: &mut Vec<Vec<u8>>) -> Rx {
    st.stats.rx_data += 1;
    if !st.peers.contains_key(&src) {
        return Rx::IgnorePeer;
    }
    if f.len() < 8 || f[..8] != LLC {
        return Rx::Format;
    }
    let f = &f[8..];
    if f.len() < 8 {
        return Rx::TooShort;
    }
    let ethertype = u16::from_be_bytes([f[6], f[7]]);
    let mut e = Vec::with_capacity(14 + f.len() - 8);
    e.extend_from_slice(&dst);
    e.extend_from_slice(&src);
    e.extend_from_slice(&ethertype.to_be_bytes());
    e.extend_from_slice(&f[8..]);
    out.push(e);
    Rx::Ok
}

fn rx_amsdu(mut f: &[u8], st: &mut State, _now: u64, out: &mut Vec<Vec<u8>>) -> Rx {
    while !f.is_empty() {
        if f.len() < 14 {
            return Rx::TooShort;
        }
        let dst: Addr = f[0..6].try_into().unwrap();
        let src: Addr = f[6..12].try_into().unwrap();
        let len = u16::from_be_bytes([f[12], f[13]]) as usize;
        f = &f[14..];
        if len > f.len() {
            return Rx::TooShort;
        }
        let r = rx_data(&f[..len], src, dst, st, out);
        if r.is_error() {
            return r;
        }
        f = &f[len..];
        if !f.is_empty() {
            let pad = (4 - (14 + len) % 4) % 4;
            if pad > f.len() {
                return Rx::TooShort;
            }
            f = &f[pad..];
        }
    }
    Rx::Ok
}

// ---- sending ----

/// radiotap for injection: the rate field only, 12 Mb/s (the driver picks its own)
fn radiotap_tx(b: &mut Vec<u8>) {
    b.extend_from_slice(&[0, 0, 9, 0, 0x04, 0, 0, 0, 24]);
}

fn ieee80211_hdr(b: &mut Vec<u8>, fc: u16, src: Addr, dst: Addr, seq: u16) {
    b.extend_from_slice(&fc.to_le_bytes());
    b.extend_from_slice(&[0, 0]);
    b.extend_from_slice(&dst);
    b.extend_from_slice(&src);
    b.extend_from_slice(&BSSID);
    b.extend_from_slice(&(seq << 4).to_le_bytes());
}

fn tlv_start(b: &mut Vec<u8>, ty: u8) -> usize {
    b.push(ty);
    b.extend_from_slice(&[0, 0]);
    b.len()
}

fn tlv_end(b: &mut [u8], start: usize) {
    let len = (b.len() - start) as u16;
    b[start - 2..start].copy_from_slice(&len.to_le_bytes());
}

fn chanseq(b: &mut Vec<u8>, st: &State) {
    let size = enc_size(st.enc).unwrap_or(2);
    b.extend_from_slice(&[(SEQ_LEN - 1) as u8, st.enc, 0, 3]);
    b.extend_from_slice(&0xffffu16.to_le_bytes());
    for c in &st.sequence {
        b.extend_from_slice(&c[..size]);
    }
}

/// a PSF or MIF with our TLVs, as OWL sends it
pub fn action_frame(st: &mut State, sub: u8, now: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(300);
    radiotap_tx(&mut b);
    let seq = st.next_ieee80211_seq();
    ieee80211_hdr(&mut b, FC_ACTION, st.self_address, st.dst, seq);
    let steady = now as u32;
    b.extend_from_slice(&[VENDOR_SPECIFIC, OUI[0], OUI[1], OUI[2], AWDL_TYPE, VERSION_COMPAT, sub, 0]);
    b.extend_from_slice(&steady.to_le_bytes());
    b.extend_from_slice(&steady.to_le_bytes());

    // synchronization parameters
    let s = &st.sync;
    let tdc = s.next_aw_tu(now);
    let pm = s.presence_mode;
    let aw = s.current_aw(now);
    let span = s.aw_period as i32 * pm as i32 - tdc as i32;
    let remaining = if (s.aw_period as i32) < span { 0 } else { s.aw_period as i32 - span } as u16;
    let t = tlv_start(&mut b, T_SYNC);
    b.push(chan_num(st.current, st.enc));
    b.extend_from_slice(&tdc.to_le_bytes());
    b.push(chan_num(st.master_chan, st.enc));
    b.push(0); // guard time
    b.extend_from_slice(&s.aw_period.to_le_bytes());
    b.extend_from_slice(&st.psf_interval.to_le_bytes());
    b.extend_from_slice(&0x1800u16.to_le_bytes());
    b.extend_from_slice(&s.aw_period.to_le_bytes()); // extended AW length
    b.extend_from_slice(&s.aw_period.to_le_bytes()); // common AW length
    b.extend_from_slice(&remaining.to_le_bytes());
    b.extend_from_slice(&[pm - 1; 4]); // min_ext, max_ext multicast, unicast, AF
    b.extend_from_slice(&st.election.master_addr);
    b.push(pm);
    b.push(0);
    b.extend_from_slice(&aw.to_le_bytes()); // next AW sequence
    b.extend_from_slice(&aw.to_le_bytes()); // AP alignment
    chanseq(&mut b, st);
    b.extend_from_slice(&[0, 0]);
    tlv_end(&mut b, t);

    // election parameters
    let e = &st.election;
    let t = tlv_start(&mut b, T_ELECTION);
    b.extend_from_slice(&[0, 0, 0, e.height as u8, 0]);
    b.extend_from_slice(&e.master_addr);
    b.extend_from_slice(&e.master_metric.to_le_bytes());
    b.extend_from_slice(&e.self_metric.to_le_bytes());
    b.extend_from_slice(&[0, 0]);
    tlv_end(&mut b, t);

    // channel sequence
    let t = tlv_start(&mut b, T_CHANSEQ);
    chanseq(&mut b, st);
    b.extend_from_slice(&[0, 0, 0]);
    tlv_end(&mut b, t);

    // election parameters v2
    let t = tlv_start(&mut b, T_ELECTION_V2);
    b.extend_from_slice(&e.master_addr);
    b.extend_from_slice(&e.sync_addr);
    b.extend_from_slice(&e.master_counter.to_le_bytes());
    b.extend_from_slice(&e.height.to_le_bytes());
    b.extend_from_slice(&e.master_metric.to_le_bytes());
    b.extend_from_slice(&e.self_metric.to_le_bytes());
    b.extend_from_slice(&[0; 8]);
    b.extend_from_slice(&e.self_counter.to_le_bytes());
    tlv_end(&mut b, t);

    // service parameters
    let t = tlv_start(&mut b, T_SERVICE);
    b.extend_from_slice(&[0; 9]);
    tlv_end(&mut b, t);

    if sub == MIF {
        // HT capabilities
        let t = tlv_start(&mut b, T_HT);
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&0x11ceu16.to_le_bytes());
        b.extend_from_slice(&[0x1b, 0xff, 0, 0]);
        tlv_end(&mut b, t);
        // our name (ARPA), as NAME then a pointer to ".local"
        let name = st.name.as_bytes();
        let t = tlv_start(&mut b, T_ARPA);
        b.push(3);
        b.push(name.len() as u8);
        b.extend_from_slice(name);
        b.extend_from_slice(&0xc00cu16.to_be_bytes());
        tlv_end(&mut b, t);
    }

    // data path state
    let social: u16 = match chan_num(st.master_chan, super::ENC_OPCLASS) {
        6 => 0x0001,
        44 => 0x0002,
        _ => 0x0004,
    };
    let t = tlv_start(&mut b, T_DATA_PATH);
    b.extend_from_slice(&0x8f24u16.to_le_bytes());
    b.extend_from_slice(b"X0\0");
    b.extend_from_slice(&social.to_le_bytes());
    b.extend_from_slice(&st.self_address);
    b.extend_from_slice(&[0, 0]);
    tlv_end(&mut b, t);

    // version
    let t = tlv_start(&mut b, T_VERSION);
    b.extend_from_slice(&[st.version, st.dev_class]);
    tlv_end(&mut b, t);
    b
}

/// an Ethernet frame from awdl0 as an AWDL data frame (None if it's too short)
pub fn data_frame(eth: &[u8], st: &mut State) -> Option<Vec<u8>> {
    if eth.len() < 14 {
        return None;
    }
    let dst: Addr = eth[0..6].try_into().ok()?;
    let src: Addr = eth[6..12].try_into().ok()?;
    let mut b = Vec::with_capacity(eth.len() + 60);
    radiotap_tx(&mut b);
    let seq = st.next_ieee80211_seq();
    ieee80211_hdr(&mut b, FC_DATA, src, dst, seq);
    b.extend_from_slice(&LLC);
    let n = st.next_sequence_number();
    b.extend_from_slice(&0x0403u16.to_le_bytes());
    b.extend_from_slice(&n.to_le_bytes());
    b.extend_from_slice(&[0, 0]);
    // OWL sends every packet as IPv6 (all awdl0 carries)
    b.extend_from_slice(&ETH_P_IPV6.to_be_bytes());
    b.extend_from_slice(&eth[14..]);
    Some(b)
}

/// a channel as written in our sequence, for tests
#[cfg(test)]
fn opclass(n: u8) -> super::Chan {
    super::chan_opclass(n).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a frame we built, turned around as if a peer sent it (radiotap with a signal, its address)
    fn as_received(mut f: Vec<u8>, from: Addr) -> Vec<u8> {
        let body = f.split_off(9);
        let mut r = vec![0, 0, 9, 0, 0x20, 0, 0, 0, (-40i8) as u8];
        r.extend_from_slice(&body);
        r[9 + 10..9 + 16].copy_from_slice(&from);
        r
    }

    #[test]
    fn our_mif_reads_back_as_a_valid_peer() {
        let them: Addr = [0x02, 1, 2, 3, 4, 5];
        let mut a = State::new("titan", them, opclass(149), 0);
        a.election.master_metric = 500;
        let mif = action_frame(&mut a, MIF, 1_000_000);
        let me: Addr = [0x02, 9, 9, 9, 9, 9];
        let mut b = State::new("me", me, opclass(149), 0);
        let mut out = Vec::new();
        assert_eq!(rx(&as_received(mif, them), &mut b, 1_000_000, &mut out), Rx::Ok);
        let p = &b.peers[&them];
        assert!(p.is_valid);
        assert_eq!(p.name, "titan");
        assert_eq!(p.version, 0x34);
        assert_eq!(p.election.master_metric, 500);
        assert_eq!(p.sequence, [opclass(149); SEQ_LEN]);
        assert_eq!(b.events, vec![super::super::PeerEvent::Added(them)]);
        // after the election it is our master, and its sync parameters move our clock
        b.clean_peers(1_000_000);
        assert!(b.election.is_sync_master(&them));
        let psf = action_frame(&mut a, PSF, 1_000_000 + 5000);
        assert_eq!(rx(&as_received(psf, them), &mut b, 1_000_000 + 5000, &mut out), Rx::Ok);
        assert_eq!(b.sync.next_aw_tu(1_000_000 + 5000), a.sync.next_aw_tu(1_000_000 + 5000));
    }

    #[test]
    fn data_both_ways() {
        let me: Addr = [0x02, 9, 9, 9, 9, 9];
        let peer: Addr = [0x02, 1, 1, 1, 1, 1];
        let mut st = State::new("me", me, opclass(149), 0);
        let mut eth = Vec::new();
        eth.extend_from_slice(&me);
        eth.extend_from_slice(&peer);
        eth.extend_from_slice(&0x86ddu16.to_be_bytes());
        eth.extend_from_slice(b"an ipv6 packet");
        let f = data_frame(&eth, &mut st).unwrap();
        // unknown sender: dropped; once it's a peer: the same Ethernet frame comes out
        let mut out = Vec::new();
        assert_eq!(rx(&as_received(f.clone(), peer), &mut st, 0, &mut out), Rx::IgnorePeer);
        st.peer_add(peer, 0);
        assert_eq!(rx(&as_received(f, peer), &mut st, 0, &mut out), Rx::Ok);
        assert_eq!(out[0], eth);
    }

    #[test]
    fn radiotap_fields() {
        // TSFT, flags (FCS), rate, channel, then signal -50 dBm
        let mut r = vec![0, 0, 0, 0, 0x2f, 0, 0, 0];
        r.extend_from_slice(&[0; 8]); // TSFT at 8
        r.push(0x10); // flags
        r.push(12); // rate
        r.extend_from_slice(&[0x71, 0x16, 0xa0, 0x00]); // channel at 18 (aligned)
        r.push((-50i8) as u8);
        let n = r.len() as u16;
        r[2..4].copy_from_slice(&n.to_le_bytes());
        assert_eq!(radiotap(&r), Some((r.len(), 0x10, Some(-50))));
    }
}
