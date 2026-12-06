//! A contact changed on the phone and on the server since they last agreed: a three-way merge
//! against the text they agreed on (the base). Lines that can be many (numbers, addresses for
//! email, postal addresses, links, Apple's labels) merge line by line: what either side added is
//! kept, what either side removed goes. A property there is one of (the name, the company, the
//! birthday, the note, the photo) takes the side that changed it; changed on both sides to
//! different things, the server's wins and the phone's is kept in the note ("On this phone:
//! ..."), so nothing typed is lost. With no base (both sides new), the server's card is the base.

use crate::vcard::{Card, Prop};

/// properties a card has one of
const SINGLE: [&str; 17] =
    ["VERSION", "UID", "FN", "N", "ORG", "TITLE", "ROLE", "NICKNAME", "BDAY", "ANNIVERSARY", "NOTE", "PHOTO", "KIND", "X-ADDRESSBOOKSERVER-KIND", "GENDER", "PRODID", "REV"];

/// what the merge did
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub card: Card,
    /// properties changed on both sides to different things
    pub conflicts: Vec<String>,
}

fn lines_of(c: &Card, name: &str) -> Vec<String> {
    c.props.iter().filter(|p| p.name == name).map(norm).collect()
}

/// a line compared without its group (Apple renumbers item groups) and with parameters sorted
fn norm(p: &Prop) -> String {
    let mut params: Vec<String> = p.params.iter().map(|(k, v)| format!("{k}={}", v.to_ascii_lowercase())).collect();
    params.sort();
    format!("{};{}:{}", p.name, params.join(";"), p.value)
}

/// the human name of a property, for the note
fn what(name: &str) -> &str {
    match name {
        "FN" | "N" => "Name",
        "ORG" => "Company",
        "TITLE" => "Job title",
        "BDAY" => "Birthday",
        "ANNIVERSARY" => "Anniversary",
        "NICKNAME" => "Nickname",
        "NOTE" => "Note",
        _ => name,
    }
}

pub fn merge(base: Option<&Card>, local: &Card, remote: &Card) -> Merged {
    let base = base.unwrap_or(remote);
    let mut out = remote.clone();
    let mut conflicts = Vec::new();
    let mut kept_note: Vec<String> = Vec::new();
    // every property name on any side, in the order they first appear
    let mut names: Vec<String> = Vec::new();
    for p in local.props.iter().chain(remote.props.iter()).chain(base.props.iter()) {
        if !names.contains(&p.name) {
            names.push(p.name.clone());
        }
    }
    for name in &names {
        // Apple's labels go with the line they label (below)
        if name == "REV" || name == "PRODID" || name == "VERSION" || name == "UID" || name == "X-ABLABEL" {
            continue;
        }
        let (b, l, r) = (lines_of(base, name), lines_of(local, name), lines_of(remote, name));
        if l == b || l == r {
            continue; // the phone didn't change it, or changed it the same way
        }
        if SINGLE.contains(&name.as_str()) {
            if r == b {
                // only the phone changed it
                let props: Vec<Prop> = local.props.iter().filter(|p| &p.name == name).cloned().collect();
                out.set_all(name, props);
            } else {
                conflicts.push(name.clone());
                if name == "NOTE" {
                    if let Some(n) = local.note() {
                        kept_note.push(n);
                    }
                } else if name != "PHOTO" && name != "N" {
                    let v: Vec<String> = local.props.iter().filter(|p| &p.name == name).map(|p| p.components().into_iter().filter(|c| !c.is_empty()).collect::<Vec<_>>().join(" ")).collect();
                    if !v.is_empty() {
                        kept_note.push(format!("{}: {}", what(name), v.join(", ")));
                    }
                }
            }
            continue;
        }
        // many: lines the phone added go in, lines the phone removed come out
        let added: Vec<&Prop> = local.props.iter().filter(|p| &p.name == name && !b.contains(&norm(p)) && !r.contains(&norm(p))).collect();
        let removed: Vec<String> = b.iter().filter(|x| !l.contains(x)).cloned().collect();
        let mut props: Vec<Prop> = out.props.iter().filter(|p| &p.name == name && !removed.contains(&norm(p))).cloned().collect();
        for p in added {
            let mut p = p.clone();
            if !p.group.is_empty() {
                // its label comes along; in a fresh group if the server uses its group already
                let g = if out.props.iter().chain(props.iter()).any(|q| q.group == p.group) { fresh_group(&out, &props) } else { p.group.clone() };
                for lab in local.props.iter().filter(|q| q.group == p.group && q.name == "X-ABLABEL") {
                    let mut lab = lab.clone();
                    lab.group = g.clone();
                    out.props.push(lab);
                }
                p.group = g;
            }
            props.push(p);
        }
        out.set_all(name, props);
    }
    // labels of groups whose line went
    let used: Vec<String> = out.props.iter().filter(|p| p.name != "X-ABLABEL").map(|p| p.group.clone()).filter(|g| !g.is_empty()).collect();
    out.props.retain(|p| p.group.is_empty() || p.name != "X-ABLABEL" || used.contains(&p.group));
    // the phone's side of a conflict, kept in the note
    kept_note.dedup();
    if !kept_note.is_empty() {
        let mut note = out.note().unwrap_or_default();
        for k in kept_note {
            if !note.contains(&k) {
                if !note.is_empty() {
                    note.push_str("\n\n");
                }
                note.push_str("On this phone: ");
                note.push_str(&k);
            }
        }
        out.set(Some(Prop::text("NOTE", &note)));
    }
    if out != *remote {
        out.touch();
    }
    Merged { card: out, conflicts }
}

fn fresh_group(c: &Card, more: &[Prop]) -> String {
    (1..)
        .map(|i| format!("item{i}"))
        .find(|g| !c.props.iter().chain(more.iter()).any(|p| &p.group == g))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vcard::Edit;

    fn card(lines: &str) -> Card {
        Card::parse(&format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u1\r\n{lines}END:VCARD\r\n")).unwrap()
    }

    #[test]
    fn numbers_from_both_sides() {
        let base = card("FN:Ann Lee\r\nN:Lee;Ann;;;\r\nTEL;TYPE=CELL:111\r\nTEL;TYPE=HOME:222\r\n");
        // phone: adds 333, removes 222; server: adds 444, renames
        let local = card("FN:Ann Lee\r\nN:Lee;Ann;;;\r\nTEL;TYPE=CELL:111\r\nTEL;TYPE=WORK:333\r\n");
        let remote = card("FN:Ann B. Lee\r\nN:Lee;Ann;B.;;\r\nTEL;TYPE=CELL:111\r\nTEL;TYPE=HOME:222\r\nTEL;TYPE=CELL:444\r\n");
        let m = merge(Some(&base), &local, &remote);
        let nums: Vec<String> = m.card.tels().into_iter().map(|t| t.number).collect();
        assert_eq!(nums, ["111", "444", "333"]);
        assert_eq!(m.card.name(), "Ann B. Lee");
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn same_field_both_sides_keeps_phones_in_note() {
        let base = card("FN:Bo\r\nORG:Old Co\r\nNOTE:hi\r\n");
        let local = card("FN:Bo\r\nORG:Phone Co\r\nNOTE:hi there\r\n");
        let remote = card("FN:Bo\r\nORG:Server Co\r\nNOTE:hello\r\n");
        let m = merge(Some(&base), &local, &remote);
        assert_eq!(m.card.org().as_deref(), Some("Server Co"));
        assert_eq!(m.conflicts, ["ORG", "NOTE"]);
        let note = m.card.note().unwrap();
        assert!(note.starts_with("hello") && note.contains("On this phone: Company: Phone Co") && note.contains("On this phone: hi there"), "{note}");
        // merging that again changes nothing more
        let again = merge(Some(&remote), &m.card, &m.card);
        assert_eq!(again.card.note().unwrap(), note);
    }

    #[test]
    fn one_side_only() {
        let base = card("FN:Cy\r\nBDAY:2000-01-02\r\n");
        let mut local = base.clone();
        let mut e = local.edit();
        e.bday = None;
        e.emails = vec!["cy@example.test".into()];
        local.apply(&e);
        let remote = card("FN:Cy\r\nBDAY:2000-01-02\r\nPHOTO;ENCODING=b:AAAA\r\n");
        let m = merge(Some(&base), &local, &remote);
        assert!(m.card.bday().is_none() && m.card.has_photo());
        assert_eq!(m.card.emails(), ["cy@example.test"]);
        assert!(m.conflicts.is_empty());
        // nothing changed on the phone: the server's card as it is
        let m = merge(Some(&base), &base, &remote);
        assert_eq!(m.card, remote);
        let _ = Edit::default();
    }

    #[test]
    fn apple_groups_dont_collide() {
        let base = card("FN:Di\r\nitem1.TEL:111\r\nitem1.X-ABLabel:Boat\r\n");
        let local = card("FN:Di\r\nitem1.TEL:111\r\nitem1.X-ABLabel:Boat\r\nitem2.TEL:222\r\nitem2.X-ABLabel:Cabin\r\n");
        let remote = card("FN:Di\r\nitem1.TEL:111\r\nitem1.X-ABLabel:Boat\r\nitem2.EMAIL:d@x.test\r\nitem2.X-ABLabel:Club\r\n");
        let m = merge(Some(&base), &local, &remote);
        let t = m.card.tels();
        assert_eq!(t.iter().map(|t| (t.number.as_str(), t.label.as_str())).collect::<Vec<_>>(), [("111", "Boat"), ("222", "Cabin")]);
        assert_eq!(m.card.emails(), ["d@x.test"]);
        // a removed labelled number takes its label along
        let local2 = card("FN:Di\r\n");
        let m = merge(Some(&base), &local2, &base);
        assert!(m.card.tels().is_empty() && !m.card.props.iter().any(|p| p.name == "X-ABLABEL"));
    }
}
