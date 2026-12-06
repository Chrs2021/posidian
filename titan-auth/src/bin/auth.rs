//! titan-auth: the screen lock's secret from a shell (lib.rs has the design).
//!
//!   titan-auth status
//!   titan-auth set-pin | set-password      reads the current secret (if one is set) and the
//!                                          new one, a line each, from stdin
//!   titan-auth clear                       reads the current secret from stdin
//!   titan-auth clear --force               as root: removes it without asking (recovery)
//!   titan-auth reset-tries                 as root: forgets the wrong answers
//!   titan-auth verify                      reads a secret from stdin: ok or wrong

use std::io::BufRead;
use titan_auth::*;

fn read_line(prompt: &str) -> String {
    eprint!("{prompt}: ");
    let mut s = String::new();
    std::io::stdin().lock().read_line(&mut s).ok();
    s.trim_end_matches(['\n', '\r']).to_string()
}

fn finish(r: Reply) -> ! {
    match &r {
        Reply::Ok => println!("ok"),
        Reply::Wrong(0) => println!("wrong"),
        Reply::Wrong(w) => println!("wrong; the next try in {}", titan_auth::wait_text(*w)),
        Reply::Wait(w) => println!("too many wrong tries: wait {}", titan_auth::wait_text(*w)),
        Reply::NoSecret => println!("no secret is set"),
        Reply::Bad(why) => println!("refused: {why}"),
        Reply::Down(why) => println!("titan-authd: {why}"),
        r => println!("{}", r.line()),
    }
    std::process::exit(if r == Reply::Ok { 0 } else { 1 })
}

fn need_root() {
    // SAFETY: no arguments, no side effects
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("titan-auth: this needs root (over ssh: ssh root@<phone> titan-auth ...)");
        std::process::exit(2);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["status"] | [] => match status() {
            Ok(st) => println!("{}", st.line()),
            Err(e) => {
                // the daemon is down: what the files say
                println!("kind {} (titan-authd: {e})", kind().map(Kind::name).unwrap_or("none"));
                std::process::exit(1);
            }
        },
        [c @ ("set-pin" | "set-password")] => {
            let k = if *c == "set-pin" { Kind::Pin } else { Kind::Password };
            let old = kind().map(|_| read_line("current"));
            let new = read_line("new");
            finish(set(k, old.as_deref(), &new));
        }
        ["clear"] => finish(clear(&read_line("current"))),
        ["clear", "--force"] => {
            need_root();
            match remove_secret() {
                Ok(()) => println!("secret removed: the lock screen unlocks without one"),
                Err(e) => {
                    eprintln!("titan-auth: {e}");
                    std::process::exit(1);
                }
            }
        }
        ["reset-tries"] => {
            need_root();
            match std::fs::remove_file(FAILURES) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    eprintln!("titan-auth: {e}");
                    std::process::exit(1);
                }
                _ => println!("wrong tries forgotten"),
            }
        }
        ["verify"] => finish(verify(&read_line("secret"))),
        _ => {
            eprintln!("usage: titan-auth status | set-pin | set-password | clear [--force] | reset-tries | verify");
            std::process::exit(2);
        }
    }
}
