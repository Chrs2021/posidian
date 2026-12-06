//! titan-touchpad's parts that don't need a display: the heat map (heat); the touchpad's events
//! (pad) and phantom touches (guard) are titan-pad's.

pub mod heat;
pub use titan_pad::{guard, pad};
