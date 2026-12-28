use rusqlite::{OptionalExtension, params};
use sepia_core::ReadingAnchor;

use super::{Library, LibraryId, Verified, interaction_time, read_anchor, retry};

pub struct ShelfBook {
    pub id: LibraryId,
    pub path: String,
    pub title: String,
    pub authors: String,
    /// Fraction of the book visible at the last navigation, or unknown for older anchors.
    pub progress: Option<f32>,
}

pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Bookmark {
    pub id: i64,
    pub anchor: ReadingAnchor,
    pub chapter: String,
    pub excerpt: String,
}

impl Library {
    pub fn shelf(&self) -> rusqlite::Result<Vec<ShelfBook>> {
        self.db
            .prepare_cached(
                "SELECT b.id, b.path, b.title, b.authors, r.progress
                 FROM books b LEFT JOIN reading_state r ON r.book_id = b.id
                 WHERE b.on_shelf = 1 ORDER BY b.last_opened_at DESC, b.id DESC",
            )?
            .query_map([], |row| {
                Ok(ShelfBook {
                    id: LibraryId(row.get(0)?),
                    path: row.get(1)?,
                    title: row.get(2)?,
                    authors: row.get(3)?,
                    progress: row.get(4)?,
                })
            })?
            .collect()
    }

    /// Keep progress and bookmarks for a later reopen. Never touch the EPUB.
    pub fn remove_from_shelf(&self, id: LibraryId) -> rusqlite::Result<()> {
        retry(|| {
            let mut stmt = self
                .db
                .prepare_cached("UPDATE books SET on_shelf=0 WHERE id=?")?;
            stmt.execute([id.0])
        })?;
        Ok(())
    }

    pub fn thumbnail(&self, id: LibraryId) -> rusqlite::Result<Option<Thumbnail>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT width,height,rgba FROM covers WHERE book_id=? AND width BETWEEN 1 AND 180
             AND height BETWEEN 1 AND 256 AND length(rgba)=width*height*4",
        )?;
        stmt.query_row([id.0], |r| {
            Ok(Thumbnail {
                width: r.get(0)?,
                height: r.get(1)?,
                rgba: r.get(2)?,
            })
        })
        .optional()
    }

    /// A shelf path may point at a different edition by the time its cover loads.
    pub fn cache_thumbnail(
        &self,
        id: LibraryId,
        file: &Verified,
        cover: &Thumbnail,
    ) -> rusqlite::Result<bool> {
        retry(|| {
            let mut stmt = self.db.prepare_cached(
                "INSERT OR REPLACE INTO covers(book_id,width,height,rgba)
                 SELECT id,?,?,? FROM books WHERE id=? AND full_hash=?",
            )?;
            stmt.execute(params![
                cover.width,
                cover.height,
                cover.rgba,
                id.0,
                file.full.as_bytes()
            ])
        })
        .map(|rows| rows == 1)
    }

    pub fn bookmarks(&self, id: LibraryId) -> rusqlite::Result<Vec<Bookmark>> {
        self.db
            .prepare_cached(
                "SELECT * FROM bookmarks WHERE book_id=? ORDER BY created_at DESC,id DESC",
            )?
            .query_map([id.0], |r| {
                Ok(Bookmark {
                    id: r.get("id")?,
                    anchor: read_anchor(r)?,
                    chapter: r.get("chapter")?,
                    excerpt: r.get("excerpt")?,
                })
            })?
            .collect()
    }

    pub fn bookmark(
        &self,
        id: LibraryId,
        a: &ReadingAnchor,
        chapter: &str,
        excerpt: &str,
    ) -> rusqlite::Result<()> {
        retry(|| {
            let mut stmt = self.db.prepare_cached(
                "INSERT INTO bookmarks
                 (book_id,spine_href,block_index,byte_offset,inline_offset,element_id,context,chapter,excerpt,created_at)
                 VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(book_id,spine_href,block_index,byte_offset,inline_offset) DO NOTHING",
            )?;
            stmt.execute(params![
                id.0,
                a.spine_href,
                a.block_index,
                a.byte_offset,
                a.inline_offset,
                a.element_id,
                a.context,
                chapter,
                excerpt,
                interaction_time()
            ])
        })?;
        Ok(())
    }

    pub fn delete_bookmark(&self, id: LibraryId, mark: i64) -> rusqlite::Result<()> {
        retry(|| {
            let mut stmt = self
                .db
                .prepare_cached("DELETE FROM bookmarks WHERE book_id=? AND id=?")?;
            stmt.execute(params![id.0, mark])
        })?;
        Ok(())
    }
}
