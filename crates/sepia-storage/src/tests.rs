use super::*;
use sepia_core::book_key_for_path;
use std::fs;
use std::sync::{Arc, Barrier};

fn register(db: &mut Library, path: &Path) -> LibraryId {
    let file = Probe::open(path).unwrap().verify().unwrap();
    db.register(&file, &BookMetadata::default()).unwrap()
}

#[test]
fn migration_is_atomic_repeatable_and_preserves_every_anchor_field() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("中文.epub");
    fs::write(&file, "first").unwrap();
    let legacy = JsonProgressStore::new(dir.path().join("progress.json"));
    let mut expected = ReadingAnchor::at("Text/第七章.xhtml", 9, 42);
    expected.inline_offset = 2;
    expected.element_id = Some("尾声".into());
    expected.context = Some("☕️ 🧑‍💻".into());
    legacy
        .save_anchor(book_key_for_path(&file), "旧书", expected.clone())
        .unwrap();
    legacy
        .save_anchor("missing.epub", "未挂载", ReadingAnchor::start_of("intro"))
        .unwrap();
    let bytes = fs::read(legacy.path()).unwrap();
    let gate = Arc::new(Barrier::new(4));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                gate.wait();
                let db = Library::open(dir.path()).unwrap();
                assert_eq!(
                    db.preview(&Probe::open(&file).unwrap()).unwrap(),
                    Some(expected.clone())
                );
            });
        }
    });
    let mut db = Library::open(dir.path()).unwrap();
    let id = register(&mut db, &file);
    let pos = db.position(id).unwrap().unwrap();
    assert_eq!(pos.anchor, expected);
    let new = ReadingAnchor::at("Text/new", 10, 44);
    db.save(id, pos.revision, pos.last_interaction_at + 1, &new)
        .unwrap();
    drop(db);
    let db = Library::open(dir.path()).unwrap();
    assert_eq!(db.position(id).unwrap().unwrap().anchor, new);
    assert_eq!(
        db.db
            .query_row("SELECT COUNT(*) FROM books", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(fs::read(legacy.path()).unwrap(), bytes);
}

#[test]
fn upgrading_v1_keeps_existing_anchors_without_guessing_a_percentage() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("library.db")).unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    db.execute_batch(
        "PRAGMA user_version = 1;
         INSERT INTO books(id,path,title,last_opened_at) VALUES(1,'old.epub','旧书',1);
         INSERT INTO reading_state VALUES(1,'chapter',2,9,0,NULL,NULL,1,1,'old',3,10,10);",
    )
    .unwrap();
    drop(db);
    // A previous version has already imported the old JSON file.
    fs::write(dir.path().join("progress.json"), "invalid").unwrap();
    let db = Library::open(dir.path()).unwrap();
    let book = &db.shelf().unwrap()[0];
    assert_eq!(book.progress, None);
    let saved = db.position(book.id).unwrap().unwrap();
    assert_eq!(saved.anchor, ReadingAnchor::at("chapter", 2, 9));
    assert_eq!(saved.revision, 3);
    db.save_with_progress(book.id, 3, 11, &saved.anchor, Some(0.375))
        .unwrap();
    drop(db);
    let reopened = Library::open(dir.path()).unwrap();
    assert_eq!(reopened.shelf().unwrap()[0].progress, Some(0.375));
}

#[test]
fn opening_an_existing_v2_library_installs_the_shelf_order_index() {
    let dir = tempfile::tempdir().unwrap();
    let db = Library::open(dir.path()).unwrap();
    db.db
        .execute_batch(
            "DROP INDEX books_shelf_order;
             PRAGMA user_version = 2;
             INSERT INTO books(path,title,last_opened_at) VALUES('old.epub','Old',1);",
        )
        .unwrap();
    drop(db);

    for _ in 0..2 {
        let db = Library::open(dir.path()).unwrap();
        assert_eq!(db.shelf().unwrap()[0].title, "Old");
        let indexed: bool = db
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('books')
                 WHERE name='books_shelf_order')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(indexed);
    }
}

#[test]
fn invalid_json_can_be_repaired_and_future_databases_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.json");
    for invalid in ["{", r#"{"schema_version":99,"books":{}}"#] {
        fs::write(&path, invalid).unwrap();
        assert!(Library::open(dir.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    fs::remove_file(path).unwrap();
    let db = Library::open(dir.path()).unwrap();
    db.db.pragma_update(None, "user_version", 88).unwrap();
    drop(db);
    assert!(Library::open(dir.path()).is_err());
    let raw = Connection::open(dir.path().join("library.db")).unwrap();
    assert_eq!(
        raw.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        88
    );
}

#[test]
fn renamed_book_keeps_progress_but_same_edges_do_not_share_state_or_weights() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Library::open(dir.path()).unwrap();
    let path = dir.path().join("a.epub");
    let mut bytes = vec![0; 2 * 65536 + 1];
    fs::write(&path, &bytes).unwrap();
    let id = register(&mut db, &path);
    let a = ReadingAnchor::at("chap", 2, 3);
    db.save(id, 0, 100, &a).unwrap();
    db.save_weights(id, &[1, 2, 3]).unwrap();
    let moved = dir.path().join("改名.epub");
    fs::rename(&path, &moved).unwrap();
    assert_eq!(register(&mut db, &moved), id);
    bytes[65536] = 1;
    fs::write(&moved, &bytes).unwrap();
    assert_eq!(
        db.preview(&Probe::open(&moved).unwrap()).unwrap(),
        Some(a.clone())
    );
    let other = register(&mut db, &moved);
    assert_ne!(id, other);
    let shelf = db.shelf().unwrap();
    assert_eq!(shelf.len(), 1);
    assert_eq!(shelf[0].id, other);
    assert!(db.position(other).unwrap().is_none());
    assert!(db.weights(other, 3).unwrap().is_none());
    assert!(db.preview(&Probe::open(&moved).unwrap()).unwrap().is_none());
    db.save(other, 0, 110, &ReadingAnchor::start_of("new"))
        .unwrap();
    assert_eq!(db.position(id).unwrap().unwrap().anchor, a);
    assert!(db.weights(id, 2).unwrap().is_none());
    assert_eq!(db.weights(id, 3).unwrap().unwrap(), vec![1, 2, 3]);
    db.db
        .execute(
            "UPDATE chapter_weights SET text_normalization_version=1",
            [],
        )
        .unwrap();
    assert!(db.weights(id, 3).unwrap().is_none());
    db.save_weights(id, &[1, 4, 3]).unwrap();
    assert_eq!(db.weights(id, 3).unwrap().unwrap(), vec![1, 4, 3]);
    db.db
        .execute("UPDATE chapter_weights SET document_model_version=999", [])
        .unwrap();
    assert!(db.weights(id, 3).unwrap().is_none());
}

#[test]
fn reimport_refreshes_metadata_but_only_open_changes_recent_reading_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Library::open(dir.path()).unwrap();
    let path = dir.path().join("old.epub");
    let other = dir.path().join("recent.epub");
    fs::write(&path, "old").unwrap();
    fs::write(&other, "recent").unwrap();
    let old = register(&mut db, &path);
    let recent = register(&mut db, &other);
    // Make both timestamps distinct and in the past, independent of clock resolution.
    db.db
        .execute("UPDATE books SET last_opened_at=id", [])
        .unwrap();

    let file = Probe::open(&path).unwrap().verify().unwrap();
    let meta = BookMetadata {
        title: "新标题".into(),
        ..Default::default()
    };
    assert_eq!(db.import(&file, &meta).unwrap(), old);
    let shelf = db.shelf().unwrap();
    assert_eq!(shelf[0].id, recent);
    assert_eq!(shelf[1].id, old);
    assert_eq!(shelf[1].title, meta.title);

    assert_eq!(db.register(&file, &meta).unwrap(), old);
    assert_eq!(db.shelf().unwrap()[0].id, old);
}

#[test]
fn old_or_delayed_window_cannot_overwrite_newer_actions() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Library::open(dir.path()).unwrap();
    let b = Library::open(dir.path()).unwrap();
    assert_eq!(
        a.db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(
        b.db.pragma_query_value(None, "busy_timeout", |r| r.get::<_, i64>(0))
            .unwrap(),
        3000
    );
    let path = dir.path().join("a.epub");
    fs::write(&path, "small").unwrap();
    let id = register(&mut a, &path);
    let early = ReadingAnchor::at("chap", 4, 10);
    let late = ReadingAnchor::at("chap", 2, 8);
    assert_eq!(a.save(id, 0, 10, &early).unwrap(), Some(1));
    assert_eq!(
        b.save_with_progress(id, 1, 20, &late, Some(0.25)).unwrap(),
        Some(2)
    );
    assert_eq!(a.save(id, 1, 15, &early).unwrap(), None);
    assert_eq!(a.save(id, 1, 20, &early).unwrap(), None);
    assert_eq!(a.position(id).unwrap().unwrap().anchor, late);
    assert_eq!(a.shelf().unwrap()[0].progress, Some(0.25));
    assert_eq!(a.save(id, 1, 21, &early).unwrap(), Some(3));
    assert_eq!(b.position(id).unwrap().unwrap().anchor, early);
    assert_eq!(b.shelf().unwrap()[0].progress, None);
}

#[test]
fn busy_is_retried_but_never_indefinitely() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Library::open(dir.path()).unwrap();
    let b = Library::open(dir.path()).unwrap();
    b.db.busy_timeout(Duration::ZERO).unwrap();
    let path = dir.path().join("a.epub");
    fs::write(&path, "small").unwrap();
    let id = register(&mut a, &path);
    let lock =
        a.db.transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
    assert_eq!(
        b.save_weights(id, &[7]).unwrap_err().sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy)
    );
    drop(lock);
    b.save_weights(id, &[7]).unwrap();
}

#[test]
fn removing_shelf_entry_preserves_source_bookmarks_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("source.epub");
    fs::write(&file, "untouched").unwrap();
    let mut db = Library::open(dir.path()).unwrap();
    let id = register(&mut db, &file);
    let mut a = ReadingAnchor::at("a", 2, 7);
    a.inline_offset = 3;
    a.context = Some("上文".into());
    db.save(id, 0, 1, &a).unwrap();
    for _ in 0..2 {
        db.bookmark(id, &a, "第三章", "摘录").unwrap();
    }
    db.cache_thumbnail(
        id,
        &Probe::open(&file).unwrap().verify().unwrap(),
        &Thumbnail {
            width: 2,
            height: 1,
            rgba: vec![23; 8],
        },
    )
    .unwrap();
    db.remove_from_shelf(id).unwrap();
    assert!(db.shelf().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "untouched");
    drop(db);
    let mut db = Library::open(dir.path()).unwrap();
    assert_eq!(register(&mut db, &file), id);
    assert_eq!(db.shelf().unwrap().len(), 1);
    assert_eq!(db.thumbnail(id).unwrap().unwrap().rgba, vec![23; 8]);
    let marks = db.bookmarks(id).unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].anchor, a);
    db.delete_bookmark(id, marks[0].id).unwrap();
    assert!(db.bookmarks(id).unwrap().is_empty());
    // A second window may still display the deleted row.
    db.bookmark(id, &a, "重新收藏", "新摘录").unwrap();
    db.delete_bookmark(id, marks[0].id).unwrap();
    assert_eq!(db.bookmarks(id).unwrap()[0].chapter, "重新收藏");
    assert_eq!(db.position(id).unwrap().unwrap().anchor, a);
}

#[test]
fn concurrent_config_writers_preserve_disjoint_edits_and_unknown_fields() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original: BTreeMap<String, i32> = (0..8).map(|i| (format!("field{i}"), 0)).collect();
    let lock = fs::File::create(path.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let gate = Barrier::new(original.len() + 1);
    std::thread::scope(|s| {
        for field in original.keys() {
            s.spawn(|| {
                let mut edit = original.clone();
                edit.insert(field.clone(), 1);
                gate.wait();
                config::save(&path, &original, &edit).unwrap();
            });
        }
        // A ninth writer is still flushing its settings on a busy volume.
        gate.wait();
        std::thread::sleep(Duration::from_millis(300));
        fs::write(&path, "other_version = 27\n").unwrap();
        drop(lock);
    });
    let all: BTreeMap<String, i32> = config::read(&path).unwrap();
    for key in original.keys() {
        assert_eq!(all[key], 1);
    }
    assert_eq!(all["other_version"], 27);
}

#[test]
fn same_path_new_edition_cannot_replace_the_original_cover() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    fs::write(&path, b"first").unwrap();
    let mut db = Library::open(dir.path()).unwrap();
    let original = register(&mut db, &path);
    fs::write(&path, b"second").unwrap();
    let other = Probe::open(&path).unwrap().verify().unwrap();
    let cover = Thumbnail {
        width: 1,
        height: 1,
        rgba: vec![0; 4],
    };
    assert!(!db.cache_thumbnail(original, &other, &cover).unwrap());
    assert!(db.thumbnail(original).unwrap().is_none());
}
