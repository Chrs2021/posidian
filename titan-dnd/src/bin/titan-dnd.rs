//! titan-dnd: Do not disturb from a shell (the library says what it does).
//!
//!   titan-dnd                 status: on or off, and until when
//!   titan-dnd on              on until turned off
//!   titan-dnd on MINUTES      on for that long
//!   titan-dnd on HH:MM        on until the clock next reads that (until 07:00)
//!   titan-dnd off
//!   titan-dnd toggle
//!   titan-dnd allows ui|notification|call|alarm   exit 0 if it may buzz/ring now, else 1
use std::process::ExitCode;
use titan_dnd::{For, State};

fn usage() -> ExitCode {
    eprintln!("usage: titan-dnd [on [MINUTES|HH:MM] | off | toggle | allows ui|notification|call|alarm]");
    ExitCode::from(2)
}

fn status() {
    let s = titan_dnd::read();
    if s.active_at(titan_dnd::now()) {
        let u = titan_dnd::until_text(&s);
        println!("on{}", if u.is_empty() { String::new() } else { format!(" {u}") });
    } else {
        println!("off");
    }
}

fn until(arg: Option<&str>) -> Option<i64> {
    match arg {
        None => Some(0),
        Some(a) if a.contains(':') => {
            let (h, m) = a.split_once(':')?;
            let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
            (h < 24 && m < 60).then(|| titan_dnd::next_clock(h, m))
        }
        Some(a) => a.parse::<i64>().ok().filter(|m| *m > 0).map(|m| titan_dnd::now() + m * 60),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match a.as_slice() {
        [] | ["status"] => {
            status();
            return ExitCode::SUCCESS;
        }
        ["on"] | ["on", _] => match until(a.get(1).copied()) {
            Some(u) => titan_dnd::set(true, u),
            None => return usage(),
        },
        ["off"] => titan_dnd::set(false, 0),
        ["toggle"] => {
            let s: State = titan_dnd::read();
            titan_dnd::set(!s.active_at(titan_dnd::now()), 0)
        }
        ["allows", what] => {
            let Some(f) = For::parse(what) else { return usage() };
            return if titan_dnd::allows(f) { ExitCode::SUCCESS } else { ExitCode::from(1) };
        }
        _ => return usage(),
    };
    match r {
        Ok(()) => {
            status();
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("titan-dnd: {e}");
            ExitCode::FAILURE
        }
    }
}
