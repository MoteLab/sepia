CREATE TABLE books (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL,
    title TEXT NOT NULL,
    authors TEXT NOT NULL DEFAULT '',
    last_opened_at INTEGER NOT NULL,
    on_shelf INTEGER NOT NULL DEFAULT 1,
    quick_hash BLOB,
    full_hash BLOB UNIQUE,
    CHECK ((quick_hash IS NULL) = (full_hash IS NULL))
);
CREATE INDEX books_path ON books(path);
CREATE INDEX books_quick ON books(quick_hash);
CREATE INDEX books_shelf_order ON books(on_shelf, last_opened_at DESC, id DESC);
-- Only imported progress lacks a verified identity. A path can subsequently
-- refer to any number of different editions, each retaining its own state.
CREATE UNIQUE INDEX legacy_path ON books(path) WHERE full_hash IS NULL;

CREATE TABLE reading_state (
    book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    spine_href TEXT NOT NULL,
    block_index INTEGER NOT NULL,
    byte_offset INTEGER NOT NULL,
    inline_offset INTEGER NOT NULL,
    element_id TEXT,
    context TEXT,
    document_model_version INTEGER NOT NULL,
    text_normalization_version INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    last_interaction_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE bookmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    spine_href TEXT NOT NULL,
    block_index INTEGER NOT NULL,
    byte_offset INTEGER NOT NULL,
    inline_offset INTEGER NOT NULL,
    element_id TEXT,
    context TEXT,
    chapter TEXT NOT NULL,
    excerpt TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(book_id, spine_href, block_index, byte_offset, inline_offset)
);

CREATE TABLE chapter_weights (
    book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    document_model_version INTEGER NOT NULL,
    text_normalization_version INTEGER NOT NULL,
    weights BLOB NOT NULL
);

CREATE TABLE covers (
    book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    rgba BLOB NOT NULL,
    CHECK (width BETWEEN 1 AND 180 AND height BETWEEN 1 AND 256 AND length(rgba) = width * height * 4)
);
