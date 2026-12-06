//! titan-radio-bridge: a world's emulated modem bridged to titan-ims (docs/worlds.md). The
//! emulator serves the radio line protocol on a Unix socket (line.rs); the bridge (bridge.rs)
//! follows the guest's calls and texts there and titan-ims's on its control socket, and keeps the
//! guest's network in step with the phone's. Texts travel as SMS PDUs (smspdu.rs); emergency
//! numbers are refused (emergency.rs); identities are made up per world (identity.rs).
//!
//! Used by the emulator worlds' front ends, those plugged in (bridge::run, on a thread of their
//! session), and by
//! titan-waydroid's fake RIL (smspdu, emergency).

pub mod bridge;
pub mod emergency;
pub mod identity;
pub mod line;
pub mod smspdu;
