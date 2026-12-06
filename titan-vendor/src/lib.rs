//! What a phone copies from its own vendor partition at first boot (docs/debian.md, "The
//! community edition"): the files pOSidian can't ship because they're MediaTek's or the module
//! makers', taken from the Android vendor partition still on the phone (inside `super`), into
//! /var/lib/titan-vendor/firmware. The image's /lib/firmware has links to them there.
//!
//! - copied as they are: the CONNSYS firmware (Wi-Fi, Bluetooth, FM: WMT_SOC.cfg, the ROM
//!   patches, WIFI_RAM_CODE_6759, BT_FW.cfg, the FM patch and coefficients and fm_cust.cfg) and
//!   the speaker amplifier's preset (etc/smartpa_params);
//! - found inside libraries, each by its checksum or its shape, with no code of the vendor's run:
//!   the GPS DSP's patch in lib/libmnl.so (tools/gnss/extract-patch.py's search), the video
//!   encoder's rate-control code in lib/libvcodecdrv.so (what tools/re/emu_venc.py's emulation
//!   gives: 0x4040 bytes the library keeps as they are), and the two cameras' lens-shading tables
//!   in lib64/<sensor>_mipi_raw_tuning.so (tools/camera/gen-lsc.py's: the shading NVRAM default is
//!   a constant the library copies, a 16-byte header then four 0x6000-byte tables);
//! - made from libraries' tables: the cameras' pass-2 tuning (colour, gamma, noise reduction,
//!   sharpening) from lib64's libCamera_<sensor>mipiraw_*.so, redoing what the stock HAL does
//!   with them (dip.rs).
//!
//! The source holds checksums only, never bytes of those files.

pub mod dip;

use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const DEST: &str = "/var/lib/titan-vendor/firmware";
/// the record of the last copy, beside the files
pub const MANIFEST: &str = "manifest.json";

/// a file copied as it is: (in the vendor partition, its name in /lib/firmware)
pub const COPIES: [(&str, &str); 9] = [
    ("firmware/WMT_SOC.cfg", "WMT_SOC.cfg"),
    ("firmware/ROMv4_be_patch_1_0_hdr.bin", "ROMv4_be_patch_1_0_hdr.bin"),
    ("firmware/ROMv4_be_patch_1_1_hdr.bin", "ROMv4_be_patch_1_1_hdr.bin"),
    ("firmware/WIFI_RAM_CODE_6759", "WIFI_RAM_CODE_6759"),
    ("firmware/BT_FW.cfg", "BT_FW.cfg"),
    ("firmware/fm_cust.cfg", "fm_cust.cfg"),
    ("firmware/mt6631_fm_v1_patch.bin", "mt6631_fm_v1_patch.bin"),
    ("firmware/mt6631_fm_v1_coeff.bin", "mt6631_fm_v1_coeff.bin"),
    ("etc/smartpa_params/fs16xx_01s_mono.preset", "fs16xx_01s_mono.preset"),
];
pub const GNSS: &str = "titan/mt6631-gnss-patch.bin";
pub const VENC: &str = "titan/venc_rc.bin";
pub const SENSORS: [&str; 2] = ["ov16880", "ov8865"];

/// every file the image links to, by its /lib/firmware name
pub fn all_names() -> Vec<String> {
    let mut v: Vec<String> = COPIES.iter().map(|(_, n)| n.to_string()).collect();
    v.push(GNSS.into());
    v.push(VENC.into());
    v.extend(SENSORS.iter().map(|s| lsc_name(s)));
    v.extend(SENSORS.iter().map(|s| dip::file_name(s)));
    v
}

pub fn lsc_name(sensor: &str) -> String {
    format!("titan/lsc-{sensor}.bin")
}

/// what each one is for, in words (the setup page's list)
pub fn purpose(name: &str) -> &'static str {
    match name {
        "WMT_SOC.cfg" | "ROMv4_be_patch_1_0_hdr.bin" | "ROMv4_be_patch_1_1_hdr.bin" => "Wi-Fi, Bluetooth and FM chip",
        "WIFI_RAM_CODE_6759" => "Wi-Fi",
        "BT_FW.cfg" => "Bluetooth",
        "fm_cust.cfg" | "mt6631_fm_v1_patch.bin" | "mt6631_fm_v1_coeff.bin" => "FM radio",
        "fs16xx_01s_mono.preset" => "Speaker tuning",
        GNSS => "GPS",
        VENC => "Video recording",
        _ if name.starts_with("titan/lsc-") => "Camera colour shading",
        _ if name.starts_with("titan/dip-") => "Camera colour and noise tuning",
        _ => "",
    }
}

// ---- CRC-32 (IEEE, as zlib's) ----

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (i, e) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *e = c;
    }
    t
}

pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = !0u32;
    for &b in data {
        c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

// ---- the GPS patch ----

/// the image this phone's GNSS DSP takes (61440 bytes), by its CRC-32
const GNSS_IMAGE_CRC: u32 = 0x5A78_74A9;
/// the patch header after its size field: [u16 0x8000] [u16 0x8004] [u16 0x007B]
const GNSS_MARK: [u8; 6] = [0x00, 0x80, 0x04, 0x80, 0x7B, 0x00];

/// the 8-byte header and the image, as extract-patch.py writes them
pub fn find_gnss_patch(lib: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    while let Some(k) = find(&lib[i..], &GNSS_MARK) {
        let at = i + k + GNSS_MARK.len();
        if at >= 8 {
            let size = u16::from_le_bytes([lib[at - 8], lib[at - 7]]) as usize * 2;
            if let Some(image) = lib.get(at..at + size)
                && crc32(image) == GNSS_IMAGE_CRC
            {
                return Some(lib[at - 8..at + size].to_vec());
            }
        }
        i += k + 1;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---- the encoder's rate-control code ----

const VENC_LEN: usize = 0x4040;
/// CRC-32 of its first 64 bytes (a cheap test at each offset), and of all of it
const VENC_HEAD_CRC: u32 = 0x6235_C1F5;
const VENC_CRC: u32 = 0xA1DE_5924;

pub fn find_venc_rc(lib: &[u8]) -> Option<Vec<u8>> {
    if lib.len() < VENC_LEN {
        return None;
    }
    let t = crc_table();
    // the code sits on a word boundary in the library's data
    (0..=lib.len() - VENC_LEN).step_by(4).find_map(|at| {
        let mut c = !0u32;
        for &b in &lib[at..at + 64] {
            c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
        }
        (!c == VENC_HEAD_CRC && crc32(&lib[at..at + VENC_LEN]) == VENC_CRC).then(|| lib[at..at + VENC_LEN].to_vec())
    })
}

// ---- the lens-shading tables ----

const LSC_TABLE: usize = 16 * 16 * 96;
const LSC_STEP: usize = 0x6000;
const LSC_LUTS: usize = 4;
/// the shading NVRAM's first two words, as both sensors' libraries have them
const LSC_WORDS: [u32; 2] = [5, 0x298];
/// gen-lsc.py's output for this phone's two sensors, by CRC-32: a match says the tables are the
/// ones the tool's emulation gives (another vendor build's still go in, said so)
pub const LSC_CRC: [(&str, u32); 2] = [("ov16880", 0x32FA_3700), ("ov8865", 0xAFA1_6EF8)];

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// gen-lsc.py's file: a 32-byte header ("TLSC", version 1, tables, bytes a table, calibration
/// width, height, grid points a side, 0) and the tables that aren't empty
pub fn find_lsc(lib: &[u8]) -> Option<Vec<u8>> {
    let need = 16 + LSC_STEP * (LSC_LUTS - 1) + LSC_TABLE;
    if lib.len() < need {
        return None;
    }
    (0..=lib.len() - need).step_by(4).find_map(|at| {
        if word(lib, at) != LSC_WORDS[0] || word(lib, at + 4) != LSC_WORDS[1] {
            return None;
        }
        let w2 = word(lib, at + 8);
        let (cal_w, grid, cal_h) = (w2 >> 16, w2 & 0xff, word(lib, at + 12));
        if grid != 17 || (w2 >> 8) & 0xff != 17 || !(640..=8192).contains(&cal_w) || !(480..=8192).contains(&cal_h) {
            return None;
        }
        let tables: Vec<&[u8]> = (0..LSC_LUTS)
            .map(|i| &lib[at + 16 + i * LSC_STEP..at + 16 + i * LSC_STEP + LSC_TABLE])
            .filter(|t| t.iter().any(|&b| b != 0))
            .collect();
        if tables.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(32 + tables.len() * LSC_TABLE);
        out.extend_from_slice(b"TLSC");
        for v in [1, tables.len() as u32, LSC_TABLE as u32, cal_w, cal_h, grid, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for t in tables {
            out.extend_from_slice(t);
        }
        Some(out)
    })
}

// ---- the vendor partition inside super ----

/// where `vendor` is inside `super`: (byte offset, bytes), from the dynamic partitions' metadata
/// (liblp: the geometry at 4096, the primary metadata at 4096 + 2 x 4096; a single linear extent)
pub fn vendor_extent(sup: &mut (impl Read + Seek)) -> io::Result<(u64, u64)> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut geo = [0u8; 4096];
    sup.seek(SeekFrom::Start(4096))?;
    sup.read_exact(&mut geo)?;
    if word(&geo, 0) != 0x616C_4467 {
        return Err(bad("super has no dynamic partitions' geometry"));
    }
    let meta_max = word(&geo, 40) as u64;
    let mut head = vec![0u8; 256];
    let start = 4096 * 3;
    sup.seek(SeekFrom::Start(start))?;
    sup.read_exact(&mut head)?;
    if word(&head, 0) != 0x414C_5030 {
        return Err(bad("super's metadata header isn't there"));
    }
    let header_size = word(&head, 8) as u64;
    let tables_size = word(&head, 44) as u64;
    if header_size > 4096 || tables_size > meta_max {
        return Err(bad("super's metadata is larger than it says it can be"));
    }
    // the table descriptors: partitions, extents (offset, count, entry size each)
    let d = 4 + 2 + 2 + 4 + 32 + 4 + 32;
    let (pt_off, pt_num, pt_size) = (word(&head, d) as usize, word(&head, d + 4) as usize, word(&head, d + 8) as usize);
    let (ex_off, ex_num, ex_size) = (word(&head, d + 12) as usize, word(&head, d + 16) as usize, word(&head, d + 20) as usize);
    let mut tables = vec![0u8; tables_size as usize];
    sup.seek(SeekFrom::Start(start + header_size))?;
    sup.read_exact(&mut tables)?;
    for k in 0..pt_num {
        let e = tables.get(pt_off + k * pt_size..pt_off + (k + 1) * pt_size).ok_or_else(|| bad("short partition table"))?;
        let name = String::from_utf8_lossy(&e[..36]).trim_end_matches('\0').to_string();
        if name != "vendor" && name != "vendor_a" {
            continue;
        }
        let (first, num) = (word(e, 40) as usize, word(e, 44) as usize);
        if num != 1 || first >= ex_num {
            return Err(bad("vendor isn't one extent"));
        }
        let x = tables.get(ex_off + first * ex_size..ex_off + (first + 1) * ex_size).ok_or_else(|| bad("short extent table"))?;
        let sectors = u64::from_le_bytes(x[0..8].try_into().unwrap());
        let kind = word(x, 8);
        let target = u64::from_le_bytes(x[12..20].try_into().unwrap());
        if kind != 0 {
            return Err(bad("vendor's extent isn't linear"));
        }
        return Ok((target * 512, sectors * 512));
    }
    Err(bad("super has no vendor partition"))
}

/// a partition's device by its GPT name, from sysfs (before udev has made /dev/disk/by-partlabel)
pub fn partition(name: &str) -> Option<PathBuf> {
    for e in fs::read_dir("/sys/class/block").ok()?.flatten() {
        let ue = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
        if ue.lines().any(|l| l == format!("PARTNAME={name}")) {
            return Some(Path::new("/dev").join(e.file_name()));
        }
    }
    None
}

// ---- the copy ----

#[derive(Debug, Clone, PartialEq)]
pub struct Got {
    pub name: String,
    /// bytes written, or why not
    pub result: Result<usize, String>,
    /// for a table found by its shape: whether it's the one this project checked
    pub checked: Option<bool>,
}

/// everything from a vendor tree (the partition mounted, or a copy) into `dest`
pub fn copy_all(vendor: &Path, dest: &Path) -> Vec<Got> {
    let mut out = Vec::new();
    let mut put = |name: &str, data: io::Result<Vec<u8>>, checked: Option<bool>| {
        let result = data.and_then(|d| {
            let p = dest.join(name);
            fs::create_dir_all(p.parent().unwrap())?;
            let tmp = p.with_extension("new");
            fs::write(&tmp, &d)?;
            fs::rename(&tmp, &p)?;
            Ok(d.len())
        });
        out.push(Got { name: name.into(), result: result.map_err(|e| e.to_string()), checked });
    };
    let missing = |what: &str| io::Error::new(io::ErrorKind::NotFound, what.to_string());
    for (from, name) in COPIES {
        put(name, fs::read(vendor.join(from)), None);
    }
    let found = |lib: &str, f: fn(&[u8]) -> Option<Vec<u8>>, what: &str| -> io::Result<Vec<u8>> {
        let b = fs::read(vendor.join(lib))?;
        f(&b).ok_or_else(|| missing(&format!("not in {lib} ({what})")))
    };
    put(GNSS, found("lib/libmnl.so", find_gnss_patch, "this phone's GPS patch"), None);
    put(VENC, found("lib/libvcodecdrv.so", find_venc_rc, "the encoder's rate-control code"), None);
    for s in SENSORS {
        let lib = format!("lib64/{s}_mipi_raw_tuning.so");
        let r = found(&lib, find_lsc, "the shading tables");
        let checked = r.as_ref().ok().map(|d| LSC_CRC.iter().any(|(n, c)| *n == s && crc32(d) == *c));
        put(&lsc_name(s), r, checked);
    }
    for (i, (s, _, _)) in dip::SENSORS.iter().enumerate() {
        let r = dip::tuning(&vendor.join("lib64"), i).map(|t| dip::to_file(&t));
        let checked = r.as_ref().ok().map(|d| dip::DIP_CRC.iter().any(|(n, c)| n == s && crc32(d) == *c));
        put(&dip::file_name(s), r, checked);
    }
    out
}

pub fn manifest_json(got: &[Got], when: u64) -> String {
    let items: Vec<serde_json::Value> = got
        .iter()
        .map(|g| {
            let mut o = serde_json::json!({ "name": g.name, "purpose": purpose(&g.name) });
            match &g.result {
                Ok(n) => o["bytes"] = (*n).into(),
                Err(e) => o["error"] = e.clone().into(),
            }
            if let Some(c) = g.checked {
                o["checked"] = c.into();
            }
            o
        })
        .collect();
    serde_json::json!({ "copied": when, "files": items }).to_string()
}

/// the files' state now: each name, its purpose and whether it's there (status, the setup page)
pub fn status(dest: &Path) -> Vec<(String, &'static str, bool)> {
    all_names()
        .into_iter()
        .map(|n| {
            let there = fs::metadata(dest.join(&n)).map(|m| m.len() > 0).unwrap_or(false);
            let p = purpose(&n);
            (n, p, there)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn gnss_search_needs_the_checksum() {
        // a header with the mark but an image of the wrong checksum: not taken
        let mut lib = vec![0u8; 64];
        lib.extend_from_slice(&[4, 0]);
        lib.extend_from_slice(&GNSS_MARK);
        lib.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(find_gnss_patch(&lib), None);
    }

    #[test]
    fn lsc_shape() {
        // a made-up NVRAM: the two words, 4640 x 3488 at 17 points, one table filled
        let mut lib = vec![0u8; 8];
        for w in [5u32, 0x298, (4640 << 16) | 0x1111, 3488] {
            lib.extend_from_slice(&w.to_le_bytes());
        }
        let start = lib.len();
        lib.resize(start + LSC_STEP * 3 + LSC_TABLE, 0);
        lib[start + LSC_STEP] = 7;
        let out = find_lsc(&lib).unwrap();
        assert_eq!(&out[..4], b"TLSC");
        assert_eq!(word(&out, 8), 1);
        assert_eq!(word(&out, 16), 4640);
        assert_eq!(word(&out, 20), 3488);
        assert_eq!(word(&out, 24), 17);
        assert_eq!(out.len(), 32 + LSC_TABLE);
        assert_eq!(out[32], 7);
        // the wrong grid: nothing
        lib[8 + 8] = 0x10;
        assert_eq!(find_lsc(&lib), None);
    }

    #[test]
    fn super_metadata() {
        // geometry at 4096, metadata header at 12288, tables after it: one partition, vendor
        let mut img = vec![0u8; 4096 * 3 + 4096];
        img[4096..4100].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        img[4096 + 40..4096 + 44].copy_from_slice(&65536u32.to_le_bytes());
        let h = 4096 * 3;
        let hs = 128u32;
        let put = |img: &mut Vec<u8>, at: usize, v: u32| img[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut img, h, 0x414C_5030);
        put(&mut img, h + 8, hs);
        put(&mut img, h + 44, 52 + 24);
        let d = h + 80;
        put(&mut img, d, 0); // partitions at 0, 1 of 52 bytes
        put(&mut img, d + 4, 1);
        put(&mut img, d + 8, 52);
        put(&mut img, d + 12, 52); // extents at 52, 1 of 24 bytes
        put(&mut img, d + 16, 1);
        put(&mut img, d + 20, 24);
        let t = h + hs as usize;
        img[t..t + 6].copy_from_slice(b"vendor");
        put(&mut img, t + 44, 1);
        let x = t + 52;
        img[x..x + 8].copy_from_slice(&(862u64 * 2048).to_le_bytes());
        img[x + 12..x + 20].copy_from_slice(&3_600_384u64.to_le_bytes());
        let (off, len) = vendor_extent(&mut io::Cursor::new(img)).unwrap();
        assert_eq!(off, 3_600_384 * 512);
        assert_eq!(len, 862 * 1024 * 1024);
    }

    #[test]
    fn names() {
        let n = all_names();
        assert_eq!(n.len(), 15);
        assert!(n.iter().all(|x| !purpose(x).is_empty()));
    }
}
