use rusqlite::{OptionalExtension, params};
use sepia_core::ReadingAnchor;

use super::{Library, LibraryId, interaction_time, read_anchor, retry};

pub struct ShelfBook {
    pub id: LibraryId,
    pub path: String,
    pub title: String,
    pub authors: String,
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
        self.db.prepare("SELECT id,path,title,authors FROM books WHERE on_shelf=1 ORDER BY last_opened_at DESC,id DESC")?
            .query_map([],|r|Ok(ShelfBook{id: LibraryId(r.get(0)?),path:r.get(1)?,title:r.get(2)?,authors:r.get(3)?}))?.collect()
    }

    /// Keep progress and bookmarks for a later reopen. Never touch the EPUB.
    pub fn remove_from_shelf(&self, id: LibraryId) -> rusqlite::Result<()> {
        retry(|| {
            self.db
                .execute("UPDATE books SET on_shelf=0 WHERE id=?", [id.0])
        })?;
        Ok(())
    }

    pub fn thumbnail(&self, id: LibraryId) -> rusqlite::Result<Option<Thumbnail>> {
        self.db
            .query_row(
                "SELECT width,height,rgba FROM covers WHERE book_id=? AND width BETWEEN 1 AND 180
                            AND height BETWEEN 1 AND 256 AND length(rgba)=width*height*4",
                [id.0],
                |r| {
                    Ok(Thumbnail {
                        width: r.get(0)?,
                        height: r.get(1)?,
                        rgba: r.get(2)?,
                    })
                },
            )
            .optional()
    }

    pub fn cache_thumbnail(&self, id: LibraryId, cover: &Thumbnail) -> rusqlite::Result<()> {
        retry(|| {
            self.db.execute(
                "INSERT OR REPLACE INTO covers(book_id,width,height,rgba) VALUES(?,?,?,?)",
                params![id.0, cover.width, cover.height, cover.rgba],
            )
        })?;
        Ok(())
    }

    pub fn bookmarks(&self, id: LibraryId) -> rusqlite::Result<Vec<Bookmark>> {
        self.db
            .prepare("SELECT * FROM bookmarks WHERE book_id=? ORDER BY created_at DESC,id DESC")?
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
            self.db.execute("INSERT INTO bookmarks
          (book_id,spine_href,block_index,byte_offset,inline_offset,element_id,context,chapter,excerpt,created_at)
          VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(book_id,spine_href,block_index,byte_offset,inline_offset) DO NOTHING",
          params![id.0,a.spine_href,a.block_index,a.byte_offset,a.inline_offset,a.element_id,a.context,chapter,excerpt,interaction_time()])
        })?;
        Ok(())
    }

    pub fn delete_bookmark(&self, id: LibraryId, mark: i64) -> rusqlite::Result<()> {
        retry(|| {
            self.db.execute(
                "DELETE FROM bookmarks WHERE book_id=? AND id=?",
                params![id.0, mark],
            )
        })?;
        Ok(())
    }
}
