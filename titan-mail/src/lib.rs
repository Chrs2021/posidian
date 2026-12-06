//! titan-mail's library: the mail protocols and everything that isn't the window, so it can be
//! tested on its own. net (TCP and TLS), imap, pop3, smtp, mime (reading and writing messages),
//! store (the copy on the phone), sync (an account's worker thread). The accounts, their
//! passwords and Google sign-ins are the Accounts app's (account, google: titan-account's).

pub mod account;
pub use titan_account::google;
pub mod imap;
pub mod mime;
pub mod net;
pub mod pop3;
pub mod smtp;
pub mod store;
pub mod sync;
