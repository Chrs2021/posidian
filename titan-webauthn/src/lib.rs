//! titan-webauthn: WebAuthn (passkeys and security keys) for WebKitGTK apps, which WebKitGTK
//! itself lacks (WebKit bug 205350). A CTAP 2 client in Rust talks to security keys over USB
//! HID, NFC ones included through titan-nfc fido-bridge; a page script gives the page
//! navigator.credentials; `webkit::attach` joins them for a WebKitGTK 6 web view.
//!
//! Security rests on three things done here as a browser does them: the origin comes from the
//! web view, never from the page; the RP ID a page names must be its own domain or a parent of
//! it that isn't a public suffix; and only the top frame can ask (frames can't reach the
//! isolated world's message handler, nor the top document's events).

pub mod ctap;
pub mod hid;
pub mod hybrid;
pub mod rp;
pub mod webauthn;
#[cfg(feature = "webkit")]
pub mod webkit;
