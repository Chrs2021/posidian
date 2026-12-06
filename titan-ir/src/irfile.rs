//! Flipper Zero ".ir" files (the format of Flipper-IRDB).
//!
//! ```text
//! Filetype: IR signals file
//! Version: 1
//! #
//! name: Power
//! type: parsed
//! protocol: NECext
//! address: 04 00 00 00
//! command: 08 00 00 00
//! #
//! name: Vol_up
//! type: raw
//! frequency: 38000
//! duty_cycle: 0.330000
//! data: 9024 4512 579 ...
//! ```

use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Clone)]
pub enum Kind {
    Parsed { protocol: String, address: u32, command: u32 },
    Raw { frequency: u32, timings: Vec<u32> },
}

#[derive(Debug, Clone)]
pub struct Signal {
    pub name: String,
    pub kind: Kind,
}

#[derive(Default)]
struct Partial {
    name: String,
    kind: String,
    protocol: String,
    address: u32,
    command: u32,
    frequency: u32,
    data: Vec<u32>,
}

impl Partial {
    fn finish(self) -> Option<Signal> {
        let kind = match self.kind.as_str() {
            "parsed" => Kind::Parsed {
                protocol: self.protocol,
                address: self.address,
                command: self.command,
            },
            "raw" => Kind::Raw {
                frequency: if self.frequency > 0 { self.frequency } else { 38000 },
                timings: self.data,
            },
            _ => return None,
        };
        Some(Signal { name: self.name, kind })
    }
}

/// "04 00 00 00" -> 4 (little endian bytes)
fn le_bytes(value: &str) -> u32 {
    value
        .split_whitespace()
        .take(4)
        .enumerate()
        .map(|(i, b)| u32::from_str_radix(b, 16).unwrap_or(0) << (8 * i))
        .sum()
}

pub fn parse(text: &str) -> Vec<Signal> {
    let mut out = Vec::new();
    let mut cur: Option<Partial> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        if key == "name" {
            if let Some(p) = cur.take().and_then(Partial::finish) {
                out.push(p);
            }
            cur = Some(Partial { name: value.to_string(), ..Default::default() });
            continue;
        }
        let Some(p) = cur.as_mut() else { continue }; // file header
        match key.as_str() {
            "type" => p.kind = value.to_string(),
            "protocol" => p.protocol = value.to_string(),
            "address" => p.address = le_bytes(value),
            "command" => p.command = le_bytes(value),
            "frequency" => p.frequency = value.parse().unwrap_or(38000),
            "data" => {
                p.data = value.split_whitespace().filter_map(|v| v.parse().ok()).collect()
            }
            _ => {}
        }
    }
    if let Some(p) = cur.and_then(Partial::finish) {
        out.push(p);
    }
    out
}

pub fn load(path: &Path) -> io::Result<Vec<Signal>> {
    let bytes = fs::read(path)?;
    Ok(parse(&String::from_utf8_lossy(&bytes)))
}
