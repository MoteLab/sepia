//! Local library. Only verified content identities can modify a book's state.
pub mod config;
mod fingerprint;
mod shelf;
pub use shelf::{Bookmark, ShelfBook, Thumbnail};

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use fingerprint::{Probe, Verified};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use sepia_core::{
    BookMetadata, DOCUMENT_MODEL_VERSION, JsonProgressStore, ReadingAnchor,
    TEXT_NORMALIZATION_VERSION,
};

const SCHEMA: i64 = 2;

/// Microseconds since the epoch. Capture this at input, not at flush or exit.
pub fn interaction_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}

fn retry<T>(mut op: impl FnMut() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    for ms in [10, 40] {
        match op() {
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                std::thread::sleep(Duration::from_millis(ms));
            }
            result => return result,
        }
    }
    op()
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct LibraryId(i64);

pub struct Library {
    db: Connection,
    session: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Position {
    pub anchor: ReadingAnchor,
    pub revision: i64,
    pub last_interaction_at: i64,
}

fn read_anchor(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReadingAnchor> {
    Ok(ReadingAnchor {
        spine_href: row.get("spine_href")?,
        block_index: row.get("block_index")?,
        byte_offset: row.get("byte_offset")?,
        inline_offset: row.get("inline_offset")?,
        element_id: row.get("element_id")?,
        context: row.get("context")?,
    })
}

impl Library {
    /// Import v0.1–v0.2 data exactly once. The version and all rows commit
    /// together, even when two processes start for the first time concurrently.
    pub fn open(directory: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let mut db = Connection::open(directory.join("library.db")).map_err(io::Error::other)?;
        db.busy_timeout(Duration::from_millis(3000))
            .map_err(io::Error::other)?;
        db.pragma_update(None, "foreign_keys", true)
            .map_err(io::Error::other)?;
        let version =
            |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
        let current = version(&db).map_err(io::Error::other)?;
        if !(0..=SCHEMA).contains(&current) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported library schema {current}"),
            ));
        }
        let mode: String = retry(|| db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)))
            .map_err(io::Error::other)?;
        if mode != "wal" {
            return Err(io::Error::other("SQLite WAL unavailable"));
        }
        db.pragma_update(None, "synchronous", "NORMAL")
            .map_err(io::Error::other)?;
        if current < SCHEMA {
            let legacy = if current == 0 {
                JsonProgressStore::new(directory.join("progress.json")).load_all()?
            } else {
                Default::default()
            };
            retry(|| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let previous = version(&tx)?;
                if previous == 0 {
                    tx.execute_batch(include_str!("schema.sql"))?;
                    for (path, book) in &legacy.books {
                        let time = book.updated_at_unix_ms.saturating_mul(1000).min(i64::MAX as u64) as i64;
                        tx.execute("INSERT INTO books(path,title,last_opened_at) VALUES(?,?,?)", params![path,book.title,time])?;
                        let a = &book.anchor;
                        tx.execute("INSERT INTO reading_state
                            (book_id,spine_href,block_index,byte_offset,inline_offset,element_id,context,
                             document_model_version,text_normalization_version,session_id,revision,last_interaction_at,updated_at)
                            VALUES(?,?,?,?,?,?,?,?,?,'json',1,?10,?10)",
                            params![tx.last_insert_rowid(),a.spine_href,a.block_index,a.byte_offset,a.inline_offset,
                                    a.element_id,a.context,book.document_model_version,book.text_normalization_version,time])?;
                    }
                }
                if previous < 2 {
                    // An anchor alone doesn't identify the old pagination or chapter weights.
                    tx.execute_batch(
                        "ALTER TABLE reading_state ADD COLUMN progress REAL CHECK(progress BETWEEN 0 AND 1);",
                    )?;
                    tx.pragma_update(None, "user_version", SCHEMA)?;
                }
                tx.commit()
            }).map_err(io::Error::other)?;
        }
        // Libraries already at v2 may predate the shelf index.
        retry(|| {
            db.execute_batch(
                "CREATE INDEX IF NOT EXISTS books_shelf_order
                 ON books(on_shelf, last_opened_at DESC, id DESC);",
            )
        })
        .map_err(io::Error::other)?;
        Ok(Self {
            db,
            session: format!("{}-{}", std::process::id(), interaction_time()),
        })
    }

    /// Only suggest a unique candidate, preferring a path-only legacy row.
    /// Never disclose a writable ID before full verification.
    pub fn preview(&self, probe: &Probe) -> rusqlite::Result<Option<ReadingAnchor>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT COALESCE(
                (SELECT id FROM books WHERE path=? AND full_hash IS NULL),
                (SELECT MIN(id) FROM books WHERE quick_hash=? HAVING COUNT(*)=1))",
        )?;
        let id = stmt.query_row(params![probe.path, probe.quick.as_bytes()], |row| {
            row.get::<_, Option<i64>>(0)
        })?;
        match id {
            Some(id) => Ok(self.position(LibraryId(id))?.map(|p| p.anchor)),
            None => Ok(None),
        }
    }

    /// Record an actual open and move this book to the front of recent reading.
    pub fn register(
        &mut self,
        file: &Verified,
        meta: &BookMetadata,
    ) -> rusqlite::Result<LibraryId> {
        self.upsert_book(file, meta, Some(interaction_time()))
    }

    /// Add or refresh a shelf entry without changing an existing reading timestamp.
    pub fn import(&mut self, file: &Verified, meta: &BookMetadata) -> rusqlite::Result<LibraryId> {
        self.upsert_book(file, meta, None)
    }

    fn upsert_book(
        &mut self,
        file: &Verified,
        meta: &BookMetadata,
        opened_at: Option<i64>,
    ) -> rusqlite::Result<LibraryId> {
        let authors = meta.authors.join("、");
        let added_at = opened_at.unwrap_or_else(interaction_time);
        retry(|| {
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = tx
                .query_row(
                    "SELECT id FROM books WHERE full_hash=? OR (path=? AND full_hash IS NULL)
                 ORDER BY full_hash IS NULL LIMIT 1",
                    params![file.full.as_bytes(), file.path],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let id = tx.query_row(
                "INSERT INTO books(id,path,title,authors,last_opened_at,quick_hash,full_hash)
                 VALUES(?,?,?,?,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET on_shelf=1,path=excluded.path,title=excluded.title,
                 authors=excluded.authors,last_opened_at=COALESCE(?,books.last_opened_at),
                 quick_hash=excluded.quick_hash,full_hash=excluded.full_hash RETURNING id",
                params![
                    id,
                    file.path,
                    meta.title,
                    authors,
                    added_at,
                    file.quick.as_bytes(),
                    file.full.as_bytes(),
                    opened_at
                ],
                |row| row.get(0),
            )?;
            // The shelf opens by path. If that path now contains a different
            // edition, keep its previous state without a second misleading tile.
            tx.execute(
                "UPDATE books SET on_shelf=0 WHERE path=? AND id<>? AND on_shelf=1",
                params![file.path, id],
            )?;
            tx.commit()?;
            Ok(LibraryId(id))
        })
    }

    pub fn position(&self, id: LibraryId) -> rusqlite::Result<Option<Position>> {
        let mut stmt = self
            .db
            .prepare_cached("SELECT * FROM reading_state WHERE book_id=?")?;
        stmt.query_row([id.0], |row| {
            Ok(Position {
                anchor: read_anchor(row)?,
                revision: row.get("revision")?,
                last_interaction_at: row.get("last_interaction_at")?,
            })
        })
        .optional()
    }

    /// A stale window may resume writing only after a *newer* user action.
    /// An equal timestamp is allowed only for the revision the caller saw.
    pub fn save(
        &self,
        id: LibraryId,
        revision: i64,
        at: i64,
        a: &ReadingAnchor,
    ) -> rusqlite::Result<Option<i64>> {
        self.save_with_progress(id, revision, at, a, None)
    }

    /// Save the visible fraction alongside the anchor, subject to the same revision check.
    pub fn save_with_progress(
        &self,
        id: LibraryId,
        revision: i64,
        at: i64,
        a: &ReadingAnchor,
        progress: Option<f32>,
    ) -> rusqlite::Result<Option<i64>> {
        retry(|| {
            let mut stmt = self.db.prepare_cached(
                "INSERT INTO reading_state
                 (book_id,spine_href,block_index,byte_offset,inline_offset,element_id,context,
                  document_model_version,text_normalization_version,session_id,revision,last_interaction_at,updated_at,progress)
                 VALUES(?,?,?,?,?,?,?,?,?,?,1,?,?,?)
                 ON CONFLICT(book_id) DO UPDATE SET
                 spine_href=excluded.spine_href,block_index=excluded.block_index,byte_offset=excluded.byte_offset,
                 inline_offset=excluded.inline_offset,element_id=excluded.element_id,context=excluded.context,
                 document_model_version=excluded.document_model_version,text_normalization_version=excluded.text_normalization_version,
                 session_id=excluded.session_id,revision=reading_state.revision+1,
                 last_interaction_at=excluded.last_interaction_at,updated_at=excluded.updated_at,progress=excluded.progress
                 WHERE excluded.last_interaction_at > reading_state.last_interaction_at OR
                 (reading_state.revision=? AND excluded.last_interaction_at=reading_state.last_interaction_at)
                 RETURNING revision",
            )?;
            stmt.query_row(
                params![
                    id.0,
                    a.spine_href,
                    a.block_index,
                    a.byte_offset,
                    a.inline_offset,
                    a.element_id,
                    a.context,
                    DOCUMENT_MODEL_VERSION,
                    TEXT_NORMALIZATION_VERSION,
                    self.session,
                    at,
                    interaction_time(),
                    progress,
                    revision
                ],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn save_weights(&self, id: LibraryId, weights: &[u64]) -> rusqlite::Result<()> {
        let bytes: Vec<_> = weights.iter().flat_map(|w| w.to_le_bytes()).collect();
        retry(|| {
            let mut stmt = self.db.prepare_cached(
                "INSERT OR REPLACE INTO chapter_weights(book_id,document_model_version,text_normalization_version,weights)
                 VALUES(?,?,?,?)",
            )?;
            stmt.execute(params![
                id.0,
                DOCUMENT_MODEL_VERSION,
                TEXT_NORMALIZATION_VERSION,
                bytes
            ])
        })?;
        Ok(())
    }

    pub fn weights(&self, id: LibraryId, len: usize) -> rusqlite::Result<Option<Vec<u64>>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT weights FROM chapter_weights WHERE book_id=? AND document_model_version=?
             AND text_normalization_version=? AND length(weights)=?",
        )?;
        let bytes: Option<Vec<u8>> = stmt
            .query_row(
                params![
                    id.0,
                    DOCUMENT_MODEL_VERSION,
                    TEXT_NORMALIZATION_VERSION,
                    len.saturating_mul(8) as i64
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(bytes
            .map(|b| {
                b.as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| u64::from_le_bytes(*c))
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty() && !v.contains(&0)))
    }
}

#[cfg(test)]
mod tests;
