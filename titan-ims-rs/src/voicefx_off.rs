//! The voice effect's stand-in for builds without the voicefx feature (the voice changer itself,
//! voicefx.rs, is personal and kept in posidian-voicefx): the same interface, no effect. The
//! voice command is refused and status says voice_fx false, so the dialer shows no Voice page.
#![allow(dead_code)]

pub const AVAILABLE: bool = false;

pub struct PitchShifter;

impl PitchShifter {
    pub fn new(_rate: u32, _semitones: f32) -> PitchShifter {
        PitchShifter
    }
    pub fn set(&mut self, _semitones: f32) {}
    pub fn ratio(&self) -> f32 {
        1.0
    }
    pub fn process(&mut self, _pcm: &mut [i16]) {}
    pub fn process_bytes(&mut self, _pcm: &mut [u8]) {}
}

/// no shift, whatever was asked
pub fn semitones(_pitch: f32, _octave: i32) -> f32 {
    0.0
}
