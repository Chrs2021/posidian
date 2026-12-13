//! The messages titan-ims keeps (docs/modem.md, "IMS"): the same file and tables.
//! Root's only, and nothing from it reaches a log.
use rusqlite::{params, Connection};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

pub const PATH: &str = "/var/lib/titan-ims/messages.sqlite3";

pub struct Thread {
    pub peer: String,
    pub body: String,
    pub at: i64,
    pub outgoing: bool,
    pub state: String,
    pub unread: i64,
    /// who wrote the last message, in a group
    pub sender: Option<String>,
}

pub struct Message {
    pub body: String,
    pub at: i64,
    pub outgoing: bool,
    pub state: String,
    /// who wrote it, for an incoming message in a group (titan-ims, since 2026-12-11)
    pub sender: Option<String>,
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &str) -> rusqlite::Result<Db> {
        if let Some(dir) = Path::new(path).parent() {
            let _ = std::fs::DirBuilder::new().recursive(true).mode(0o770).create(dir);
        }
        let c = Connection::open(path)?;
        // shared with titan-ims (root) through the titan group; only the owner may change it
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660));
        c.busy_timeout(Duration::from_secs(5))?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY, at INTEGER, peer TEXT, dir TEXT, body TEXT, state TEXT);
             CREATE INDEX IF NOT EXISTS messages_peer ON messages (peer, id);",
        )?;
        // a group message's writer (titan-ims adds the column too; whichever opens first)
        let has: i64 = c.query_row("SELECT count(*) FROM pragma_table_info('messages') WHERE name = 'sender'", [], |r| r.get(0))?;
        if has == 0 {
            c.execute_batch("ALTER TABLE messages ADD COLUMN sender TEXT")?;
        }
        Ok(Db(c))
    }

    /// Conversations, newest first, each with its last message
    pub fn threads(&self) -> rusqlite::Result<Vec<Thread>> {
        let mut q = self.0.prepare_cached(
            "SELECT m.peer, m.body, m.at, m.dir, m.state,
                    (SELECT count(*) FROM messages u WHERE u.peer = m.peer AND u.state = 'new'), m.sender
             FROM messages m WHERE m.id IN (SELECT max(id) FROM messages GROUP BY peer)
             ORDER BY m.id DESC",
        )?;
        let rows = q.query_map([], |r| {
            Ok(Thread {
                peer: r.get(0)?,
                body: lossy(r, 1)?,
                at: r.get(2)?,
                outgoing: r.get::<_, String>(3)? == "out",
                state: r.get(4)?,
                unread: r.get(5)?,
                sender: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    /// A conversation's last `limit` messages, oldest first
    pub fn messages(&self, peer: &str, limit: i64) -> rusqlite::Result<Vec<Message>> {
        let mut q = self.0.prepare_cached(
            "SELECT body, at, dir, state, sender FROM
               (SELECT id, body, at, dir, state, sender FROM messages WHERE peer = ?1 ORDER BY id DESC LIMIT ?2)
             ORDER BY id",
        )?;
        let rows = q.query_map(params![peer, limit], |r| {
            Ok(Message {
                body: lossy(r, 0)?,
                at: r.get(1)?,
                outgoing: r.get::<_, String>(2)? == "out",
                state: r.get(3)?,
                sender: r.get(4)?,
            })
        })?;
        rows.collect()
    }

    pub fn mark_read(&self, peer: &str) -> rusqlite::Result<usize> {
        self.0.execute("UPDATE messages SET state = 'read' WHERE peer = ?1 AND state = 'new'", params![peer])
    }
}

/// Read a column as a String even when the stored bytes are not valid UTF-8 (a mis-decoded
/// binary SMS must not make the whole query fail and blank the list)
fn lossy(r: &rusqlite::Row, i: usize) -> rusqlite::Result<String> {
    let bytes = r.get_ref(i)?.as_bytes().unwrap_or(b"");
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(name: &str) -> (Db, String) {
        let dir = std::env::temp_dir().join(format!("titan-messages-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sub").join("m.sqlite3");
        let p = path.to_str().unwrap().to_string();
        (Db::open(&p).unwrap(), p)
    }

    fn add(d: &Db, at: i64, peer: &str, dir: &str, body: &str, state: &str) {
        d.0.execute("INSERT INTO messages (at, peer, dir, body, state) VALUES (?,?,?,?,?)", params![at, peer, dir, body, state]).unwrap();
    }

    #[test]
    fn threads_are_newest_first_with_unread_counts() {
        let (d, _) = fresh("threads");
        add(&d, 1, "+1", "in", "a", "new");
        add(&d, 2, "+2", "in", "b", "new");
        add(&d, 3, "+1", "out", "c", "sent");
        let t = d.threads().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].peer.as_str(), t[0].body.as_str(), t[0].unread, t[0].outgoing), ("+1", "c", 1, true));
        assert_eq!((t[1].peer.as_str(), t[1].unread), ("+2", 1));
        d.mark_read("+1").unwrap();
        assert_eq!(d.threads().unwrap()[0].unread, 0);
        assert_eq!(d.threads().unwrap()[1].unread, 1);
    }

    #[test]
    fn messages_keep_the_newest_in_order() {
        let (d, _) = fresh("messages");
        for i in 0..10 {
            add(&d, i, "+1", "in", &i.to_string(), "read");
        }
        let m = d.messages("+1", 3).unwrap();
        assert_eq!(m.iter().map(|x| x.body.as_str()).collect::<Vec<_>>(), ["7", "8", "9"]);
    }

    #[test]
    fn a_group_message_has_its_sender_and_an_old_store_gets_the_column() {
        let dir = std::env::temp_dir().join(format!("titan-messages-test-{}-sender", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.sqlite3");
        {
            let old = Connection::open(&p).unwrap();
            old.execute_batch(
                "CREATE TABLE messages (id INTEGER PRIMARY KEY, at INTEGER, peer TEXT, dir TEXT, body TEXT, state TEXT);
                 INSERT INTO messages (at, peer, dir, body, state) VALUES (1, '+1,+2', 'in', 'old', 'read');",
            )
            .unwrap();
        }
        let d = Db::open(p.to_str().unwrap()).unwrap();
        d.0.execute("INSERT INTO messages (at, peer, dir, body, state, sender) VALUES (2, '+1,+2', 'in', 'new', 'new', '+2')", []).unwrap();
        let m = d.messages("+1,+2", 10).unwrap();
        assert_eq!(m.iter().map(|x| x.sender.as_deref()).collect::<Vec<_>>(), [None, Some("+2")]);
        assert_eq!(d.threads().unwrap()[0].sender.as_deref(), Some("+2"));
        drop(d);
        Db::open(p.to_str().unwrap()).unwrap(); // the column once, however often it opens
    }

    #[test]
    fn the_file_is_the_owner_and_groups_alone() {
        let (_d, p) = fresh("mode");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o660);
    }
}
