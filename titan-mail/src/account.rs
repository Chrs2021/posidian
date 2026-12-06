//! The accounts are the Accounts app's (titan-accounts; the titan-account crate): Mail uses those
//! with Mail turned on.

pub use titan_account::account::*;

/// an account as a sender
pub trait AccountExt {
    fn me(&self) -> crate::mime::Person;
}

impl AccountExt for Account {
    fn me(&self) -> crate::mime::Person {
        crate::mime::Person::new(&self.name, &self.email)
    }
}
