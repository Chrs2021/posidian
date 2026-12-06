//! The alarm's sound, made here rather than shipped: a soft rising arpeggio (C, E, G, C) of
//! plucked tones, each a few harmonics under an exponential decay, then a rest. One phrase is
//! PHRASE_S long; titan-alarmd plays it over and over, louder each time.

pub const RATE: u32 = 48_000;
/// one phrase: the four notes, then quiet
pub const PHRASE_S: f64 = 2.6;

/// the phrase as 16-bit mono samples, peak `level` (0..1)
pub fn phrase(level: f64) -> Vec<i16> {
    let n = (PHRASE_S * RATE as f64) as usize;
    let mut buf = vec![0f64; n];
    // C5 E5 G5 C6, a quarter second apart
    for (i, f) in [523.25, 659.25, 783.99, 1046.5].iter().enumerate() {
        let start = (i as f64 * 0.25 * RATE as f64) as usize;
        let len = (1.6 * RATE as f64) as usize;
        for k in 0..len.min(n - start) {
            let t = k as f64 / RATE as f64;
            // a short attack (no click), then the decay
            let env = (t / 0.004).min(1.0) * (-t * 3.2).exp();
            let s = (2.0 * std::f64::consts::PI * f * t).sin() + 0.35 * (4.0 * std::f64::consts::PI * f * t).sin() + 0.12 * (6.0 * std::f64::consts::PI * f * t).sin();
            buf[start + k] += env * s;
        }
    }
    let peak = buf.iter().fold(0f64, |m, v| m.max(v.abs())).max(1e-9);
    buf.iter().map(|v| (v / peak * level.clamp(0.0, 1.0) * 32767.0).round() as i16).collect()
}

/// a WAV file (RIFF, PCM 16-bit mono at RATE) of the samples
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrase_shape() {
        let p = phrase(0.5);
        assert_eq!(p.len(), (PHRASE_S * RATE as f64) as usize);
        let peak = p.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((16000..=16400).contains(&peak), "{peak}");
        // it starts at silence (no click) and ends quiet (the rest)
        assert_eq!(p[0], 0);
        assert!(p[p.len() - 100..].iter().all(|s| s.unsigned_abs() < 400));
        let w = wav(&p);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + p.len() * 2);
    }
}
