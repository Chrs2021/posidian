//! A world's made-up identities, kept between runs (the descriptor's `identity` file): the IMEI
//! (`35` and twelve random digits, Luhn checked) and the IMSI's MSIN (ten digits; the bridge puts
//! the network's MCC and MNC in front). Never the phone's own.

use std::{collections::BTreeMap, fs, io::Read, path::Path};

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b
}

fn digits(n: usize) -> String {
    random(n).iter().map(|b| char::from(b'0' + b % 10)).collect()
}

/// the Luhn check digit of `body`
pub fn luhn(body: &str) -> char {
    let sum: u32 = body
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = (b - b'0') as u32;
            if i % 2 == 0 { if d * 2 > 9 { d * 2 - 9 } else { d * 2 } } else { d }
        })
        .sum();
    char::from(b'0' + ((10 - sum % 10) % 10) as u8)
}

/// (IMEI, MSIN) from `file` (`imei=` and `imsi_msin=` lines), made up and written there the
/// first time
pub fn load(file: &Path) -> (String, String) {
    let mut kv: BTreeMap<String, String> = fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut changed = false;
    let imei = match kv.get("imei").filter(|v| v.len() == 15 && v.bytes().all(|b| b.is_ascii_digit())) {
        Some(v) => v.clone(),
        None => {
            let body = format!("35{}", digits(12));
            changed = true;
            format!("{body}{}", luhn(&body))
        }
    };
    let msin = match kv.get("imsi_msin").filter(|v| v.len() == 10 && v.bytes().all(|b| b.is_ascii_digit())) {
        Some(v) => v.clone(),
        None => {
            changed = true;
            digits(10)
        }
    };
    if changed {
        kv.insert("imei".into(), imei.clone());
        kv.insert("imsi_msin".into(), msin.clone());
        if let Some(d) = file.parent() {
            let _ = fs::create_dir_all(d);
        }
        let text: String = kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let _ = fs::write(file, text);
    }
    (imei, msin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luhn_digits() {
        assert_eq!(luhn("49015420323751"), '8');
        assert_eq!(luhn("35000000000000"), '6');
    }

    #[test]
    fn made_up_once_then_kept() {
        let f = std::env::temp_dir().join(format!("titan-radio-bridge-id-{}/identity", std::process::id()));
        let (imei, msin) = load(&f);
        assert_eq!(imei.len(), 15);
        assert!(imei.starts_with("35"));
        assert_eq!(luhn(&imei[..14]), imei.chars().last().unwrap());
        assert_eq!(msin.len(), 10);
        assert_eq!(load(&f), (imei, msin));
        fs::remove_dir_all(f.parent().unwrap()).unwrap();
    }
}
