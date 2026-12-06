//! AWDL (Apple Wireless Direct Link), ported from OWL (seemoo-lab's Open Wireless Link, C,
//! GPL-3.0-or-later; Milan Stute and others) with our changes to it (third_party/owl-titan.patch:
//! the intersect channel sequence, every peer's clock offset, the unicast guard at both slot
//! edges, the receive and transmit path delays, Macs' 2 trailing zero bytes).
//!
//! The node: its election (who is the master everyone syncs to), its sync (the availability
//! windows, AWs: 16 TU each, 4 to an extended window, EAW, of 64 TU; 16 EAWs a period, each a
//! slot of the channel sequence), its channel sequence and its peers. wire.rs reads and writes the
//! frames, daemon.rs runs it on the radio.

pub mod daemon;
pub mod wire;

use std::collections::BTreeMap;

pub type Addr = [u8; 6];

pub const SEQ_LEN: usize = 16;
pub const UNICAST_GUARD_TU: u64 = 3;
pub const MULTICAST_GUARD_TU: u64 = 16;
const RSSI_THRESHOLD: i8 = -65;
const RSSI_GRACE: i8 = -5;
const PSF_INTERVAL_MASTER_TU: u16 = 110;
const PEERS_TIMEOUT_US: u64 = 2_000_000;
pub const PEERS_CLEAN_US: u64 = 1_000_000;
const ELECTION_MAX_HEIGHT: u32 = 10;
const ELECTION_METRIC_INIT: u32 = 60;
const SYNC_THRESHOLD_TU: i64 = 3;

pub fn tu_to_us(tu: u64) -> u64 {
    tu * 1024
}

pub fn us_to_tu(us: u64) -> u64 {
    us / 1024
}

/// CLOCK_MONOTONIC in µs, OWL's clock_time_us
pub fn now_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

// ---- channels ----

/// a channel in one of the sequence's encodings: simple (the number), legacy (flags, number),
/// operating class (number, class)
pub type Chan = [u8; 2];
pub const CHAN_NULL: Chan = [0, 0];
pub const ENC_SIMPLE: u8 = 0;
pub const ENC_LEGACY: u8 = 1;
pub const ENC_OPCLASS: u8 = 3;

pub fn chan_opclass(num: u8) -> Option<Chan> {
    match num {
        6 => Some([6, 0x51]),
        44 => Some([44, 0x80]),
        149 => Some([149, 0x80]),
        _ => None,
    }
}

pub fn chan_num(c: Chan, enc: u8) -> u8 {
    match enc {
        ENC_SIMPLE | ENC_OPCLASS => c[0],
        ENC_LEGACY => c[1],
        _ => 0,
    }
}

pub fn enc_size(enc: u8) -> Option<usize> {
    match enc {
        ENC_SIMPLE => Some(1),
        ENC_LEGACY | ENC_OPCLASS => Some(2),
        _ => None,
    }
}

/// how a node that stays on one channel advertises its sequence (ours, -S)
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Strategy {
    /// our channel in all 16 slots (upstream OWL; iOS 26 stops sending unicast to it)
    Static,
    /// the sync master's slots that are on our channel, 0 elsewhere
    Intersect,
}

/// the master's slots on our channel (`chan`), the rest null; how many were kept
pub fn chanseq_intersect(ours: &mut [Chan; SEQ_LEN], theirs: &[Chan; SEQ_LEN], their_enc: u8, chan: Chan, our_enc: u8) -> usize {
    let num = chan_num(chan, our_enc);
    let mut kept = 0;
    for i in 0..SEQ_LEN {
        if num != 0 && chan_num(theirs[i], their_enc) == num {
            ours[i] = if their_enc == our_enc { theirs[i] } else { chan };
            kept += 1;
        } else {
            ours[i] = CHAN_NULL;
        }
    }
    kept
}

// ---- sync ----

#[derive(Clone, Debug)]
pub struct Sync {
    pub aw_counter: u16,
    /// µs
    pub last_update: u64,
    /// TU
    pub aw_period: u16,
    pub presence_mode: u8,
    pub meas_err: u64,
    pub meas_total: u64,
}

impl Sync {
    fn new(now: u64) -> Sync {
        Sync { aw_counter: 0, last_update: now, aw_period: 16, presence_mode: 4, meas_err: 0, meas_total: 0 }
    }

    fn eaw_tu(&self) -> u64 {
        self.presence_mode as u64 * self.aw_period as u64
    }

    pub fn next_aw_tu(&self, now: u64) -> u16 {
        let eaw = self.eaw_tu();
        let since = us_to_tu(now.wrapping_sub(self.last_update));
        (eaw - since % eaw) as u16
    }

    pub fn next_aw_us(&self, now: u64) -> u64 {
        let eaw = tu_to_us(self.eaw_tu());
        let since = now.wrapping_sub(self.last_update);
        eaw - since % eaw
    }

    pub fn current_aw(&self, now: u64) -> u16 {
        let eaw = self.eaw_tu();
        let since = us_to_tu(now.wrapping_sub(self.last_update));
        let aw = self.aw_counter as u64 + (since % eaw) / self.aw_period as u64 + self.presence_mode as u64 * (since / eaw);
        aw as u16
    }

    pub fn current_eaw(&self, now: u64) -> u16 {
        self.current_aw(now) / self.presence_mode as u16
    }

    /// our sync error against a frame's (time to its next AW, its AW counter), TU
    pub fn error_tu(&self, now: u64, time_to_next_aw: u16, aw_counter: u16) -> i64 {
        let pm = self.presence_mode as i64;
        (aw_counter as i64 / pm - self.current_eaw(now) as i64) * pm * self.aw_period as i64
            - (time_to_next_aw as i64 - self.next_aw_tu(now) as i64)
    }

    pub fn update_last(&mut self, now: u64, time_to_next_aw: u16, aw_counter: u16) {
        let eaw = self.eaw_tu();
        self.last_update = now.wrapping_sub(tu_to_us(eaw.wrapping_sub(time_to_next_aw as u64)));
        self.aw_counter = aw_counter & 0xfffc;
    }
}

// ---- election ----

#[derive(Clone, Debug, PartialEq)]
pub struct Election {
    pub master_addr: Addr,
    pub sync_addr: Addr,
    pub self_addr: Addr,
    pub height: u32,
    pub master_metric: u32,
    pub self_metric: u32,
    pub master_counter: u32,
    pub self_counter: u32,
}

impl Election {
    pub fn new(me: Addr) -> Election {
        Election {
            master_addr: me,
            sync_addr: me,
            self_addr: me,
            height: 0,
            master_metric: ELECTION_METRIC_INIT,
            self_metric: ELECTION_METRIC_INIT,
            master_counter: 0,
            self_counter: 0,
        }
    }

    pub fn is_sync_master(&self, addr: &Addr) -> bool {
        self.sync_addr == *addr
    }

    fn reset_self(&mut self) {
        self.height = 0;
        self.master_addr = self.self_addr;
        self.sync_addr = self.self_addr;
        self.master_metric = self.self_metric;
        self.master_counter = self.self_counter;
    }

    fn compare_master(a: &Election, b: &Election) -> std::cmp::Ordering {
        a.master_counter.cmp(&b.master_counter).then(a.master_metric.cmp(&b.master_metric))
    }

    /// the master: the valid peer with the highest (counter, metric), the shortest way to it, the
    /// highest address; or ourselves. True when the master or our sync node changed
    pub fn run(&mut self, peers: &BTreeMap<Addr, Peer>) -> bool {
        use std::cmp::Ordering::*;
        let (old_master, old_sync) = (self.master_addr, self.sync_addr);
        self.reset_self();
        let mut best: Option<&Election> = None;
        for p in peers.values() {
            if !p.is_valid {
                continue;
            }
            let ps = &p.election;
            if ps.height + 1 > ELECTION_MAX_HEIGHT || ps.is_sync_master(&self.self_addr) {
                continue;
            }
            let cur = best.unwrap_or(self);
            match Election::compare_master(ps, cur) {
                Less => continue,
                Equal => {
                    if ps.height > cur.height {
                        continue;
                    }
                    if ps.height == cur.height && ps.self_addr <= cur.self_addr {
                        continue;
                    }
                }
                Greater => {}
            }
            best = Some(ps);
        }
        if let Some(m) = best.cloned() {
            self.master_addr = m.master_addr;
            self.sync_addr = m.self_addr;
            self.master_metric = m.master_metric;
            self.master_counter = m.master_counter;
            self.height = m.height + 1;
        }
        old_master != self.master_addr || old_sync != self.sync_addr
    }
}

// ---- peers ----

#[derive(Clone, Debug)]
pub struct Peer {
    #[allow(dead_code)] // the table's key too; kept with the peer as OWL has it
    pub addr: Addr,
    pub last_update: u64,
    pub election: Election,
    pub sequence: [Chan; SEQ_LEN],
    /// its clock minus ours, µs, within half a 16-slot period
    pub sync_offset: i64,
    pub sequence_enc: u8,
    pub name: String,
    pub version: u8,
    pub devclass: u8,
    pub supports_v2: bool,
    pub sent_mif: bool,
    pub is_valid: bool,
}

impl Peer {
    fn new(addr: Addr) -> Peer {
        Peer {
            addr,
            last_update: 0,
            election: Election::new(addr),
            sequence: [CHAN_NULL; SEQ_LEN],
            sync_offset: 0,
            sequence_enc: ENC_SIMPLE,
            name: String::new(),
            version: 0,
            devclass: 0,
            supports_v2: false,
            sent_mif: false,
            is_valid: false,
        }
    }

    fn valid(&self) -> bool {
        self.sent_mif && self.devclass != 0 && self.version != 0
    }
}

// ---- the node ----

/// what happened to the peer table, for the daemon (neighbour entries on awdl0)
#[derive(Debug, PartialEq)]
pub enum PeerEvent {
    Added(Addr),
    Removed(Addr),
}

#[derive(Default, Debug)]
pub struct Stats {
    pub tx_action: u64,
    pub tx_data: u64,
    pub tx_data_unicast: u64,
    pub tx_data_multicast: u64,
    pub rx_action: u64,
    pub rx_data: u64,
    pub rx_unknown: u64,
}

pub struct State {
    pub self_address: Addr,
    pub name: String,
    pub version: u8,
    pub dev_class: u8,
    pub sequence_number: u16,
    pub psf_interval: u16,
    pub dst: Addr,
    pub filter_rssi: bool,
    pub strategy: Strategy,
    pub rx_delay_us: u64,
    pub tx_delay_us: u64,
    pub unicast_guard_tu: u64,
    pub election: Election,
    pub sync: Sync,
    pub enc: u8,
    pub sequence: [Chan; SEQ_LEN],
    pub master_chan: Chan,
    pub current: Chan,
    pub peers: BTreeMap<Addr, Peer>,
    pub events: Vec<PeerEvent>,
    pub stats: Stats,
    /// the 802.11 sequence number (12 bits)
    pub ieee80211_seq: u16,
    /// the sync master's presence mode and AW period last seen (for the log)
    last_master_params: (i32, i32),
}

impl State {
    pub fn new(name: &str, me: Addr, chan: Chan, now: u64) -> State {
        State {
            self_address: me,
            name: name.chars().take(64).collect(),
            version: 0x34, // 3.4
            dev_class: 1,  // macOS
            sequence_number: 0,
            psf_interval: PSF_INTERVAL_MASTER_TU,
            dst: [0xff; 6],
            filter_rssi: true,
            strategy: Strategy::Intersect,
            rx_delay_us: 0,
            tx_delay_us: 0,
            unicast_guard_tu: UNICAST_GUARD_TU,
            election: Election::new(me),
            sync: Sync::new(now),
            enc: ENC_OPCLASS,
            sequence: [chan; SEQ_LEN],
            master_chan: chan,
            current: CHAN_NULL,
            peers: BTreeMap::new(),
            events: Vec::new(),
            stats: Stats::default(),
            ieee80211_seq: 0,
            last_master_params: (-1, -1),
        }
    }

    pub fn next_sequence_number(&mut self) -> u16 {
        let s = self.sequence_number;
        self.sequence_number = self.sequence_number.wrapping_add(1);
        s
    }

    pub fn next_ieee80211_seq(&mut self) -> u16 {
        let s = self.ieee80211_seq;
        self.ieee80211_seq = (self.ieee80211_seq + 1) & 0x0fff;
        s
    }

    /// a frame from `addr`: the peer added or refreshed, and reported once it turns valid
    pub fn peer_add(&mut self, addr: Addr, now: u64) {
        let p = self.peers.entry(addr).or_insert_with(|| Peer::new(addr));
        p.last_update = now;
        if !p.is_valid && p.valid() {
            p.is_valid = true;
            crate::awdl::daemon::log_info(&format!("add peer ({})", p.name));
            self.events.push(PeerEvent::Added(addr));
        }
    }

    /// peers not heard from since `before` go
    pub fn peers_remove(&mut self, before: u64) {
        let gone: Vec<Addr> = self.peers.iter().filter(|(_, p)| p.last_update < before).map(|(a, _)| *a).collect();
        for a in gone {
            if let Some(p) = self.peers.remove(&a)
                && p.is_valid
            {
                crate::awdl::daemon::log_info(&format!("remove peer ({})", p.name));
                self.events.push(PeerEvent::Removed(a));
            }
        }
    }

    pub fn clean_peers(&mut self, now: u64) {
        self.peers_remove(now.saturating_sub(PEERS_TIMEOUT_US));
        if self.election.run(&self.peers) {
            crate::awdl::daemon::log_debug(&format!("new election tree: height {}, metric {}, counter {}", self.election.height, self.election.master_metric, self.election.master_counter));
        }
    }

    /// whether `rssi` passes, for a peer known or not
    pub fn rssi_ok(&self, src: &Addr, rssi: i8) -> bool {
        if !self.filter_rssi {
            return true;
        }
        let limit = if self.peers.contains_key(src) { RSSI_THRESHOLD.saturating_add(RSSI_GRACE) } else { RSSI_THRESHOLD };
        rssi >= limit
    }

    // ---- the schedule ----

    fn slot_at(&self, now: u64) -> usize {
        self.sync.current_eaw(now) as usize % SEQ_LEN
    }

    pub fn same_channel_as_peer(&self, now: u64, peer: &Peer) -> bool {
        let own = chan_num(self.sequence[self.slot_at(now)], self.enc);
        let theirs = chan_num(peer.sequence[self.slot_at((now as i64 + peer.sync_offset) as u64)], peer.sequence_enc);
        own != 0 && own == theirs
    }

    pub fn is_multicast_eaw(&self, now: u64) -> bool {
        let s = self.slot_at(now);
        s == 0 || s == 10
    }

    /// when a multicast frame may go, in µs: 0 now, > 0 wait (the start of the slot's guard),
    /// < 0 the slot's end is within the guard (wait that long and the guard again)
    pub fn can_send_in(&self, now: u64, guard_tu: u64) -> i64 {
        let next_aw = self.sync.next_aw_us(now);
        let guard = tu_to_us(guard_tu);
        let eaw = tu_to_us(64);
        if next_aw < guard {
            -((guard - next_aw) as i64)
        } else if eaw - next_aw < guard {
            (guard - (eaw - next_aw)) as i64
        } else {
            0
        }
    }

    /// when a unicast frame to `peer` may go, µs (0: now): only in a slot we share, and clear of
    /// both of its edges by the guard
    pub fn can_send_unicast_in(&self, peer: &Peer, now: u64, guard_tu: u64) -> u64 {
        let next_aw = self.sync.next_aw_us(now);
        let guard = tu_to_us(guard_tu);
        let eaw = tu_to_us(64);
        if !self.same_channel_as_peer(now, peer) {
            return next_aw;
        }
        if next_aw < guard {
            return next_aw + guard;
        }
        if eaw - next_aw < guard {
            return guard - (eaw - next_aw);
        }
        0
    }

    /// the channel timer: our sequence (with no master to intersect with, our channel in every
    /// slot) and the slot's channel as the current one; µs to the next slot
    pub fn switch_channel(&mut self, now: u64) -> u64 {
        if self.strategy == Strategy::Intersect && self.election.is_sync_master(&self.self_address) {
            let all = [self.master_chan; SEQ_LEN];
            if all != self.sequence {
                self.sequence = all;
                crate::awdl::daemon::log_info("intersect: we are master, all 16 slots");
            }
        }
        let new = self.sequence[self.slot_at(now)];
        let n = chan_num(new, self.enc);
        if n != 0 && n != chan_num(self.current, self.enc) {
            crate::awdl::daemon::log_debug(&format!("channel {n} (slot {})", self.slot_at(now)));
            self.current = new;
        }
        self.sync.next_aw_us(now)
    }

    // ---- what a peer's TLVs say ----

    /// the sync parameters: a peer's clock offset, and the master's time for ours
    pub fn on_sync_params(&mut self, src: Addr, val: &[u8], now: u64) -> Result<bool, ()> {
        let ttna = le16(val, 1)?;
        let awc = le16(val, 29)?;
        if !self.election.is_sync_master(&src) {
            let period_tu = SEQ_LEN as i64 * self.sync.presence_mode as i64 * self.sync.aw_period as i64;
            let mut err = self.sync.error_tu(now, ttna, awc) % period_tu;
            if err >= period_tu / 2 {
                err -= period_tu;
            } else if err < -period_tu / 2 {
                err += period_tu;
            }
            if let Some(p) = self.peers.get_mut(&src) {
                p.sync_offset = err * 1024;
            }
            return Ok(false);
        }
        if let Some(p) = self.peers.get_mut(&src) {
            p.sync_offset = 0;
        }
        let pm = *val.get(27).ok_or(())? as i32;
        let awp = le16(val, 5)? as i32;
        if (pm, awp) != self.last_master_params {
            crate::awdl::daemon::log_info(&format!("sync master: presence mode {pm}, aw period {awp}"));
            self.last_master_params = (pm, awp);
        }
        self.sync.meas_total += 1;
        let err = self.sync.error_tu(now, ttna, awc);
        if !(-SYNC_THRESHOLD_TU..=SYNC_THRESHOLD_TU).contains(&err) {
            self.sync.meas_err += 1;
        }
        self.sync.update_last(now, ttna, awc);
        Ok(true)
    }

    /// a peer's channel sequence (and, from our master, ours: the intersect)
    pub fn on_chanseq(&mut self, src: Addr, val: &[u8]) -> Result<(), ()> {
        let count = *val.first().ok_or(())?;
        if count as usize + 1 != SEQ_LEN {
            return Err(());
        }
        if *val.get(2).ok_or(())? > 0 {
            return Err(());
        }
        if *val.get(3).ok_or(())? as u32 + 1 != self.sync.presence_mode as u32 {
            return Err(());
        }
        if le16(val, 4)? != 0xffff {
            return Err(());
        }
        let enc = *val.get(1).ok_or(())?;
        let size = enc_size(enc).ok_or(())?;
        let mut list = [CHAN_NULL; SEQ_LEN];
        for (i, c) in list.iter_mut().enumerate() {
            let off = 6 + i * size;
            let b = val.get(off..off + size).ok_or(())?;
            c[..size].copy_from_slice(b);
        }
        if let Some(p) = self.peers.get_mut(&src) {
            p.sequence_enc = enc;
            p.sequence = list;
        }
        if self.strategy == Strategy::Intersect && self.election.is_sync_master(&src) {
            let mut ours = [CHAN_NULL; SEQ_LEN];
            let kept = chanseq_intersect(&mut ours, &list, enc, self.master_chan, self.enc);
            if kept > 0 && ours != self.sequence {
                self.sequence = ours;
                crate::awdl::daemon::log_info(&format!("intersect: {kept}/16 slots on ch {}", chan_num(self.master_chan, self.enc)));
            }
        }
        Ok(())
    }
}

pub fn le16(b: &[u8], off: usize) -> Result<u16, ()> {
    Ok(u16::from_le_bytes(b.get(off..off + 2).ok_or(())?.try_into().map_err(|_| ())?))
}

pub fn le32(b: &[u8], off: usize) -> Result<u32, ()> {
    Ok(u32::from_le_bytes(b.get(off..off + 4).ok_or(())?.try_into().map_err(|_| ())?))
}

pub fn addr(b: &[u8], off: usize) -> Result<Addr, ()> {
    b.get(off..off + 6).ok_or(())?.try_into().map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_arithmetic() {
        // last update at 1_000_000 µs, counter 8: 100 TU later we are 36 TU into AW 14 (EAW 3)
        let mut s = Sync::new(1_000_000);
        s.aw_counter = 8;
        let now = 1_000_000 + tu_to_us(100);
        assert_eq!(s.next_aw_tu(now), 64 - 100 % 64);
        assert_eq!(s.current_aw(now), 8 + (100 % 64) / 16 + 4 * (100 / 64));
        assert_eq!(s.current_eaw(now), (8 + 2 + 4) / 4);
        // a master in step with us: no error; one EAW ahead: +64 TU
        let (ttna, awc) = (s.next_aw_tu(now), s.current_aw(now));
        assert_eq!(s.error_tu(now, ttna, awc), 0);
        assert_eq!(s.error_tu(now, ttna, awc + 4), 64);
        // following it puts our window where it says
        s.update_last(now, 20, 41);
        assert_eq!(s.next_aw_tu(now), 20);
        assert_eq!(s.aw_counter, 40);
    }

    #[test]
    fn election_picks_the_highest() {
        let me = [2, 0, 0, 0, 0, 1];
        let mut e = Election::new(me);
        let mut peers = BTreeMap::new();
        let mut p = Peer::new([2, 0, 0, 0, 0, 9]);
        p.is_valid = true;
        p.election.master_metric = 400;
        p.election.master_counter = 5;
        peers.insert(p.addr, p.clone());
        assert!(e.run(&peers));
        assert_eq!(e.sync_addr, p.addr);
        assert_eq!(e.height, 1);
        // a peer syncing to us is never our master (no cycles)
        let mut q = Peer::new([2, 0, 0, 0, 0, 7]);
        q.is_valid = true;
        q.election.master_counter = 9;
        q.election.sync_addr = me;
        peers.insert(q.addr, q);
        e.run(&peers);
        assert_eq!(e.sync_addr, p.addr);
        // nobody valid: ourselves
        for v in peers.values_mut() {
            v.is_valid = false;
        }
        assert!(e.run(&peers));
        assert_eq!(e.sync_addr, me);
    }

    #[test]
    fn intersect_keeps_our_channel() {
        let mut theirs = [CHAN_NULL; SEQ_LEN];
        for (i, c) in theirs.iter_mut().enumerate() {
            *c = if i % 4 == 0 { [149, 0x80] } else { [6, 0x51] };
        }
        let mut ours = [CHAN_NULL; SEQ_LEN];
        assert_eq!(chanseq_intersect(&mut ours, &theirs, ENC_OPCLASS, [149, 0x80], ENC_OPCLASS), 4);
        assert_eq!(ours[4], [149, 0x80]);
        assert_eq!(ours[5], CHAN_NULL);
    }

    #[test]
    fn unicast_gate() {
        let me = [2, 0, 0, 0, 0, 1];
        let mut st = State::new("t", me, [149, 0x80], 0);
        let mut p = Peer::new([2, 0, 0, 0, 0, 2]);
        p.sequence = [[149, 0x80]; SEQ_LEN];
        p.sequence_enc = ENC_OPCLASS;
        // mid-slot: now; 1 TU into the slot: wait out the 3 TU guard
        assert_eq!(st.can_send_unicast_in(&p, tu_to_us(32), 3), 0);
        assert_eq!(st.can_send_unicast_in(&p, tu_to_us(1), 3), tu_to_us(2));
        // a slot the peer isn't on: the next slot
        p.sequence[0] = CHAN_NULL;
        st.sync.last_update = 0;
        assert_eq!(st.can_send_unicast_in(&p, tu_to_us(10), 3), tu_to_us(54));
    }
}
