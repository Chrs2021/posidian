//! titan-contacts: the phone's contacts and call log, shared by the phone app (titan-dialer),
//! Messages, Calendar's birthdays and titan-call-watch.
//!
//! - vcard: vCard 3.0/4.0, read and written line for line (what isn't edited goes back as it came)
//! - phone: numbers matched however they're written
//! - store: contacts.json, safe for readers at any time and for several writers (flock)
//! - merge: a contact changed on both sides merged against what they last agreed on
//! - calllog: calls.json, written by titan-call-watch as calls end; the calls-in-calendar opt-in
//! - carddav, sync (feature "sync"): two-way CardDAV sync with the Accounts app's accounts
//!   (Google by its OAuth sign-in, iCloud by an app-specific password, any CardDAV server), and
//!   calls copied to a calendar when the user opted in

pub mod calllog;
pub mod merge;
pub mod phone;
pub mod store;
pub mod vcard;

#[cfg(feature = "sync")]
pub mod carddav;
#[cfg(feature = "sync")]
pub mod sync;
#[cfg(feature = "sync")]
pub mod callcal;
