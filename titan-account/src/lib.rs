//! titan-account: the accounts the Accounts app (titan-accounts) keeps for Mail, Calendar and
//! Notes, in one place (account), Google's OAuth sign-in with the scopes each service needs
//! (google), CalDAV (dav: discovery, calendars, events and journals over WebDAV) and the
//! iCalendar they carry (ical). TLS is rustls with the Mozilla roots (tls).

pub mod account;
pub mod dav;
pub mod google;
pub mod ical;
pub mod qr;
pub mod tls;
