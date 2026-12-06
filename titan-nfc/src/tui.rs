//! Interactive terminal UI for NFC testing (crossterm). Pick a mode, tap a
//! tag, watch the result. Runs in the foot terminal or over SSH.
//!
//! An NFC worker thread owns the controller and keeps polling; the UI thread
//! renders and reads the keyboard. They talk over two channels.

use crate::nci::to_hex;
use crate::{init, rf, tags};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode},
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType},
    QueueableCommand,
};
use std::io::{stdout, Write};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

#[derive(Clone)]
enum Mode {
    Read,
    Dump,
    WriteUrl(String),
    WriteText(String),
}

impl Mode {
    fn label(&self) -> String {
        match self {
            Mode::Read => "READ NDEF".into(),
            Mode::Dump => "DUMP pages".into(),
            Mode::WriteUrl(u) => format!("WRITE URL  {u}"),
            Mode::WriteText(t) => format!("WRITE text {t}"),
        }
    }
}

enum Cmd {
    SetMode(Mode),
    Quit,
}

enum Ev {
    Status(String),
    Log(String),
    Tag(Vec<String>),
    Result(Vec<String>),
}

fn worker(cmd_rx: Receiver<Cmd>, ev_tx: Sender<Ev>) {
    let mut c = match init() {
        Ok(c) => c,
        Err(e) => {
            let _ = ev_tx.send(Ev::Status(format!("controller error: {e}")));
            return;
        }
    };
    let _ = ev_tx.send(Ev::Status(format!(
        "ST21NFC ready · NCI {}.{} · max payload {}",
        c.nci_version >> 4,
        c.nci_version & 0xF,
        c.max_ctrl_payload
    )));
    if let Err(e) = rf::start_polling(&mut c) {
        let _ = ev_tx.send(Ev::Status(format!("discovery error: {e}")));
        return;
    }
    let mut mode = Mode::Read;
    loop {
        loop {
            match cmd_rx.try_recv() {
                Ok(Cmd::SetMode(m)) => {
                    let _ = ev_tx.send(Ev::Log(format!("mode: {}", m.label())));
                    mode = m;
                }
                Ok(Cmd::Quit) | Err(TryRecvError::Disconnected) => {
                    let _ = rf::stop(&mut c);
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        match rf::wait_tag(&mut c, Duration::from_millis(250)) {
            Ok(Some(tag)) => {
                let mut tl = vec![tag.describe(), format!("UID {}", to_hex(&tag.uid))];
                if let Some(sak) = tag.sel_res {
                    tl.push(format!("SAK {sak:#04x}"));
                }
                let _ = ev_tx.send(Ev::Tag(tl));
                let result = match &mode {
                    Mode::Read => match tags::read_ndef(&mut c, &tag) {
                        Ok(msg) => ndef_lines(&msg),
                        Err(e) => vec![format!("read: {e}")],
                    },
                    Mode::Dump => match tags::dump_t2(&mut c, &tag, 44) {
                        Ok(s) => s.lines().map(String::from).collect(),
                        Err(e) => vec![format!("dump: {e}")],
                    },
                    Mode::WriteUrl(u) => write_result(&mut c, &tag, crate::ndef::uri(u)),
                    Mode::WriteText(t) => write_result(&mut c, &tag, crate::ndef::text(t, "en")),
                };
                let _ = ev_tx.send(Ev::Result(result));
                let _ = ev_tx.send(Ev::Log("tag handled".into()));
                rf::resume_discovery(&mut c);
            }
            Ok(None) => {}
            Err(e) => {
                let _ = ev_tx.send(Ev::Log(format!("rf: {e}")));
                rf::resume_discovery(&mut c);
            }
        }
    }
}

fn write_result(c: &mut crate::Ctrl, tag: &rf::Tag, msg: Vec<u8>) -> Vec<String> {
    match tags::write_ndef(c, tag, &msg) {
        Ok(()) => vec![format!("wrote {} bytes OK", msg.len())],
        Err(e) => vec![format!("write: {e}")],
    }
}

fn ndef_lines(msg: &[u8]) -> Vec<String> {
    let mut out = vec![format!("NDEF {} bytes:", msg.len())];
    match crate::ndef::parse(msg) {
        Ok(rs) if !rs.is_empty() => out.extend(rs.iter().map(crate::ndef::describe)),
        Ok(_) => out.push("(empty)".into()),
        Err(e) => out.push(format!("unparsable: {e}")),
    }
    out
}

/// terminal restored on drop
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        let mut o = stdout();
        let _ = o.queue(cursor::Show);
        let _ = o.queue(terminal::LeaveAlternateScreen);
        let _ = o.flush();
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Default)]
struct State {
    status: String,
    tag: Vec<String>,
    result: Vec<String>,
    log: Vec<String>,
    input: Option<(String, String)>, // (prompt, buffer)
}

fn draw(s: &State) -> std::io::Result<()> {
    let mut o = stdout();
    let (cols, rows) = terminal::size().unwrap_or((60, 20));
    let w = cols as usize;
    o.queue(Clear(ClearType::All))?;
    let mut y = 0u16;
    let line = |o: &mut std::io::Stdout, y: &mut u16, c: Option<Color>, text: &str| -> std::io::Result<()> {
        if *y >= rows {
            return Ok(());
        }
        o.queue(cursor::MoveTo(0, *y))?;
        if let Some(c) = c {
            o.queue(SetForegroundColor(c))?;
        }
        let mut t: String = text.chars().take(w).collect();
        t.truncate(w);
        o.queue(Print(t))?;
        o.queue(ResetColor)?;
        *y += 1;
        Ok(())
    };
    line(&mut o, &mut y, Some(Color::Cyan), " titan-nfc  NFC test")?;
    line(&mut o, &mut y, Some(Color::DarkGrey), &s.status)?;
    line(&mut o, &mut y, Some(Color::DarkGrey), &"─".repeat(w))?;
    for t in &s.tag {
        line(&mut o, &mut y, Some(Color::Yellow), &format!(" {t}"))?;
    }
    if !s.result.is_empty() {
        line(&mut o, &mut y, Some(Color::DarkGrey), &"─".repeat(w))?;
        for t in &s.result {
            line(&mut o, &mut y, Some(Color::Green), &format!(" {t}"))?;
        }
    }
    // log: fill down to the help/input line
    let help_row = rows.saturating_sub(if s.input.is_some() { 2 } else { 1 });
    if y + 1 < help_row {
        line(&mut o, &mut y, Some(Color::DarkGrey), &"─".repeat(w))?;
        let avail = help_row.saturating_sub(y) as usize;
        for t in s.log.iter().rev().take(avail).rev() {
            line(&mut o, &mut y, Some(Color::Grey), &format!(" {t}"))?;
        }
    }
    if let Some((prompt, buf)) = &s.input {
        o.queue(cursor::MoveTo(0, rows.saturating_sub(2)))?;
        o.queue(SetForegroundColor(Color::White))?;
        o.queue(Print(format!(" {prompt}{buf}_")))?;
        o.queue(ResetColor)?;
    }
    o.queue(cursor::MoveTo(0, rows.saturating_sub(1)))?;
    o.queue(SetForegroundColor(Color::Cyan))?;
    o.queue(Print(" r read  d dump  u url  t text  q quit"))?;
    o.queue(ResetColor)?;
    o.flush()
}

pub fn run() -> Result<(), String> {
    terminal::enable_raw_mode().map_err(|e| e.to_string())?;
    let _guard = Guard;
    {
        let mut o = stdout();
        let _ = o.queue(terminal::EnterAlternateScreen);
        let _ = o.queue(cursor::Hide);
        let _ = o.flush();
    }
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || worker(cmd_rx, ev_tx));

    let mut s = State { status: "starting controller...".into(), ..Default::default() };
    s.log.push("hold a tag to the top of the phone".into());
    draw(&s).map_err(|e| e.to_string())?;

    loop {
        let mut dirty = false;
        loop {
            match ev_rx.try_recv() {
                Ok(Ev::Status(t)) => s.status = t,
                Ok(Ev::Log(t)) => {
                    s.log.push(t);
                    if s.log.len() > 100 {
                        s.log.remove(0);
                    }
                }
                Ok(Ev::Tag(t)) => {
                    s.tag = t;
                    s.result.clear();
                }
                Ok(Ev::Result(t)) => s.result = t,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
            dirty = true;
        }
        if event::poll(Duration::from_millis(100)).map_err(|e| e.to_string())? {
            if let Event::Key(k) = event::read().map_err(|e| e.to_string())? {
                dirty = true;
                if let Some((_prompt, buf)) = s.input.as_mut() {
                    match k.code {
                        KeyCode::Char(ch) => buf.push(ch),
                        KeyCode::Backspace => {
                            buf.pop();
                        }
                        KeyCode::Esc => s.input = None,
                        KeyCode::Enter => {
                            let (p, b) = s.input.take().unwrap();
                            let m = if p.starts_with("URL") {
                                Mode::WriteUrl(b)
                            } else {
                                Mode::WriteText(b)
                            };
                            let _ = cmd_tx.send(Cmd::SetMode(m));
                        }
                        _ => {}
                    }
                } else {
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc => {
                            let _ = cmd_tx.send(Cmd::Quit);
                            break;
                        }
                        KeyCode::Char('r') => {
                            let _ = cmd_tx.send(Cmd::SetMode(Mode::Read));
                        }
                        KeyCode::Char('d') => {
                            let _ = cmd_tx.send(Cmd::SetMode(Mode::Dump));
                        }
                        KeyCode::Char('u') => s.input = Some(("URL: ".into(), String::new())),
                        KeyCode::Char('t') => s.input = Some(("Text: ".into(), String::new())),
                        _ => {}
                    }
                }
            }
        }
        if dirty {
            draw(&s).map_err(|e| e.to_string())?;
        }
    }
    let _ = handle.join();
    Ok(())
}
