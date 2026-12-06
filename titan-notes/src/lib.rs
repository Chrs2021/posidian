//! titan-notes' library: everything but the window, so it can be tested on its own.
//!
//! - note: a note, and a source's notes as kept on the phone (one JSON file per source: the
//!   phone's own, or an account's)
//! - merge: a sync against any backend: what changed on the server comes down, what changed on
//!   the phone goes up, and a note changed in both places is kept twice
//! - imapnotes: notes as messages in an IMAP folder ("Notes"), in the form Apple's Notes and
//!   other mail apps use (one message a note, an edit a new message with the same identifier)
//! - davnotes: notes as CalDAV journal entries (VJOURNAL)
//! - worker: a source's sync on its own thread
//!
//! The accounts, their passwords and Google sign-ins are the Accounts app's (titan-account);
//! the IMAP client and the mail parser are Mail's (titan-mail).

pub mod davnotes;
pub mod imapnotes;
pub mod merge;
pub mod note;
pub mod worker;
