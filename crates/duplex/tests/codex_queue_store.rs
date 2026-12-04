//! The Codex queue store as codex-cli 0.172.0 writes it: the adapter reads whether its notice
//! is still queued, read-only, while Codex holds the store open in WAL mode.
use duplex_adapter::watch::Source;
use duplex_adapter::watch::sources::{CodexSource, QUEUE_STORE, queue_holds};
use duplex_proto::wake::NOTICE_LINE;
use jiff::tz::TimeZone;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const THREAD: &str = "01a225cd-3d10-72b3-8439-93b750f2fdc4";

/// The tables and trigger codex-cli 0.172.0 creates, as read from a live store on 2026-12-02.
const SCHEMA: &str = "
CREATE TABLE queued_items (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    queue_order INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);
CREATE TABLE queued_thread_revisions (
    revision INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL UNIQUE
);
CREATE TRIGGER queued_items_revision_after_delete AFTER DELETE ON queued_items
BEGIN
    INSERT INTO queued_thread_revisions (thread_id) VALUES (OLD.thread_id)
    ON CONFLICT(thread_id) DO UPDATE
    SET revision = (SELECT COALESCE(MAX(revision), 0) + 1 FROM queued_thread_revisions);
END;
";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "duplex-queue-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(home.join(".codex/sessions")).unwrap();
        Self(home)
    }

    fn store(&self) -> PathBuf {
        self.0.join(".codex").join(QUEUE_STORE)
    }

    /// Codex's own connection: WAL mode, kept open while the adapter reads.
    fn codex(&self) -> Connection {
        let db = Connection::open(self.store()).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn queue(db: &Connection, id: &str, thread: &str, text: &str, order: i64) {
    let payload = serde_json::json!({"UserInput": {"content": [
        {"type": "text", "text": text, "text_elements": []}],
        "client_id": "01a23545-fcdf-7e20-ad8f-79cd430dcffa"}});
    db.execute(
        "INSERT INTO queued_items VALUES (?1, ?2, ?3, ?4, 0, 0)",
        rusqlite::params![id, thread, payload.to_string(), order],
    )
    .unwrap();
}

#[test]
fn the_source_sees_its_notice_queued_then_gone() {
    let home = Home::new();
    let mut source = CodexSource::new(THREAD, &home.0, 0.0, TimeZone::UTC);
    assert_eq!(source.notice_queued(), None, "no store: nobody can say");
    let codex = home.codex();
    assert_eq!(source.notice_queued(), Some(false));
    queue(&codex, "a", THREAD, NOTICE_LINE, 1);
    assert_eq!(source.notice_queued(), Some(true));
    codex.execute("DELETE FROM queued_items", []).unwrap();
    assert_eq!(source.notice_queued(), Some(false));
    queue(
        &codex,
        "b",
        THREAD,
        "duplex-chat: you have mail; read it with bridge_receive and reply with bridge_send.",
        1,
    );
    assert_eq!(
        source.notice_queued(),
        Some(true),
        "pending from the previous adapter"
    );
}

#[test]
fn only_the_notice_in_this_thread_counts() {
    let home = Home::new();
    let codex = home.codex();
    queue(&codex, "a", "another-thread", NOTICE_LINE, 1);
    queue(&codex, "b", THREAD, "a line the owner typed", 1);
    assert_eq!(queue_holds(&home.store(), THREAD), Some(false));
    queue(&codex, "c", THREAD, NOTICE_LINE, 2);
    assert_eq!(queue_holds(&home.store(), THREAD), Some(true));
}

#[test]
fn a_row_of_unknown_shape_or_a_store_without_the_table_says_nothing() {
    let home = Home::new();
    let codex = home.codex();
    codex
        .execute(
            "INSERT INTO queued_items VALUES ('x', ?1, '{\"Other\":{}}', 1, 0, 0)",
            [THREAD],
        )
        .unwrap();
    assert_eq!(queue_holds(&home.store(), THREAD), None);
    codex.execute_batch("DROP TABLE queued_items").unwrap();
    assert_eq!(queue_holds(&home.store(), THREAD), None);
}

#[test]
fn reading_never_writes_the_store() {
    let home = Home::new();
    let codex = home.codex();
    queue(&codex, "a", THREAD, NOTICE_LINE, 1);
    let before = std::fs::read(home.store()).unwrap();
    let wal = home.0.join(".codex").join(format!("{QUEUE_STORE}-wal"));
    let wal_before = std::fs::read(&wal).unwrap();
    for _ in 0..3 {
        assert_eq!(queue_holds(&home.store(), THREAD), Some(true));
    }
    assert_eq!(std::fs::read(home.store()).unwrap(), before);
    assert_eq!(
        std::fs::read(&wal).unwrap(),
        wal_before,
        "no checkpoint by the reader"
    );
}
