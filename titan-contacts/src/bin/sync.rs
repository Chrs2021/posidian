//! titan-contacts-sync: sync the phone's contacts with the accounts that have Contacts on
//! (src/sync.rs), then copy calls to the calendar if the user turned that on (src/callcal.rs).
//! The phone app starts it when it opens, after an edit and on Refresh; titan-call-watch with
//! --calls after a call. One runs at a time: a second exits at once (unless --wait).
//!
//!   titan-contacts-sync                  every account, then calls
//!   titan-contacts-sync --account ID     one account
//!   titan-contacts-sync --calls          calls to the calendar only
//!   titan-contacts-sync --calendars      the calendars calls can go to, as JSON lines
//!   titan-contacts-sync --import FILE [--into ACCOUNT]   cards from a .vcf
//!   titan-contacts-sync --export         every contact as one .vcf, to stdout
//!
//! Prints counts and account ids, never names or numbers. TITAN_ACCOUNTS_DIR and
//! TITAN_CONTACTS_DIR move the files.

use std::process::ExitCode;
use titan_account::account;
use titan_contacts::{callcal, store, sync};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let adir = account::config_dir();
    let ddir = store::data_dir();

    if has("--export") {
        print!("{}", store::Book::load(&ddir).export());
        return ExitCode::SUCCESS;
    }
    if let Some(f) = val("--import") {
        let text = match std::fs::read_to_string(&f) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("titan-contacts-sync: {f}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let into = val("--into").unwrap_or_default();
        return match store::Book::update(&ddir, |b| b.import(&into, &text)) {
            Ok(n) => {
                println!("imported {n} contacts");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("titan-contacts-sync: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if has("--calendars") {
        for c in callcal::calendars(&adir) {
            let line = match c {
                Ok(c) => serde_json::json!({"account": c.account, "account_title": c.account_title, "calendar": c.calendar, "name": c.name}),
                Err(e) => serde_json::json!({"error": e}),
            };
            println!("{line}");
        }
        return ExitCode::SUCCESS;
    }

    let lock = if has("--wait") { store::Lock::take(&ddir, "sync.lock").map(Some) } else { store::Lock::try_take(&ddir, "sync.lock") };
    let _lock = match lock {
        Ok(Some(l)) => l,
        Ok(None) => {
            println!("a sync is already running");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("titan-contacts-sync: {}: {e}", ddir.display());
            return ExitCode::FAILURE;
        }
    };
    let mut ok = true;
    if !has("--calls") {
        let only = val("--account");
        for a in sync::accounts(&adir, &ddir) {
            if only.as_deref().is_some_and(|o| o != a.id) {
                continue;
            }
            match sync::sync_account(&a, &adir, &ddir) {
                Ok(r) => println!("contacts {}: {} down, {} up, {} deleted, {} merged", a.id, r.down, r.up, r.deleted, r.conflicts),
                Err(e) => {
                    ok = false;
                    eprintln!("contacts {}: {e}", a.id);
                }
            }
        }
    }
    match callcal::push(&adir, &ddir) {
        Ok(0) => {}
        Ok(n) => println!("calls: {n} copied to the calendar"),
        Err(e) => {
            ok = false;
            eprintln!("calls: {e}");
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
