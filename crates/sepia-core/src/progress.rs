use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{
    DOCUMENT_MODEL_VERSION, ReadingAnchor, STORAGE_SCHEMA_VERSION, TEXT_NORMALIZATION_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedBookProgress {
    pub book_key: String,
    pub title: String,
    pub document_model_version: u32,
    pub text_normalization_version: u32,
    pub anchor: ReadingAnchor,
    pub updated_at_unix_ms: u64,
}

impl SavedBookProgress {
    pub fn new(
        book_key: impl Into<String>,
        title: impl Into<String>,
        anchor: ReadingAnchor,
        updated_at_unix_ms: u64,
    ) -> Self {
        Self {
            book_key: book_key.into(),
            title: title.into(),
            document_model_version: DOCUMENT_MODEL_VERSION,
            text_normalization_version: TEXT_NORMALIZATION_VERSION,
            anchor,
            updated_at_unix_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressFile {
    pub schema_version: u32,
    pub books: BTreeMap<String, SavedBookProgress>,
}

impl Default for ProgressFile {
    fn default() -> Self {
        Self {
            schema_version: STORAGE_SCHEMA_VERSION,
            books: BTreeMap::new(),
        }
    }
}

/// Local reading positions shared by windows using the same JSON file.
#[derive(Debug, Clone)]
pub struct JsonProgressStore {
    path: PathBuf,
}

impl JsonProgressStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_all(&self) -> std::io::Result<ProgressFile> {
        match fs::read_to_string(&self.path) {
            Ok(raw) => {
                let file: ProgressFile = serde_json::from_str(&raw).map_err(|e| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("invalid progress json: {e}"),
                    )
                })?;
                if file.schema_version != STORAGE_SCHEMA_VERSION {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unsupported progress schema: {}", file.schema_version),
                    ));
                }
                Ok(file)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProgressFile::default()),
            Err(e) => Err(e),
        }
    }

    pub fn get(&self, book_key: &str) -> std::io::Result<Option<SavedBookProgress>> {
        let file = self.load_all()?;
        Ok(file.books.get(book_key).cloned())
    }

    pub fn save_anchor(
        &self,
        book_key: impl Into<String>,
        title: impl Into<String>,
        anchor: ReadingAnchor,
    ) -> std::io::Result<SavedBookProgress> {
        let entry = SavedBookProgress::new(book_key, title, anchor, now_unix_ms());
        self.write_if(&entry, |_| true)?;
        Ok(entry)
    }

    /// A first paint only creates a missing entry. When inputs share the same
    /// millisecond, require the exact record last read or written by this window.
    /// A competing position that wins the comparison is a successful no-op.
    pub fn save_if_newer(
        &self,
        entry: &SavedBookProgress,
        first_paint: bool,
        known: Option<&SavedBookProgress>,
    ) -> io::Result<bool> {
        self.write_if(entry, |current| {
            !first_paint
                && (entry.updated_at_unix_ms > current.updated_at_unix_ms
                    || (entry.updated_at_unix_ms == current.updated_at_unix_ms
                        && known == Some(current)))
        })
    }

    fn write_if(
        &self,
        entry: &SavedBookProgress,
        replace: impl FnOnce(&SavedBookProgress) -> bool,
    ) -> io::Result<bool> {
        let _lock = crate::atomic_file::lock(&self.path.with_added_extension("lock"))?;
        let mut data = self.load_all()?;
        if let Some(current) = data.books.get(&entry.book_key)
            && !replace(current)
        {
            return Ok(false);
        }
        data.books.insert(entry.book_key.clone(), entry.clone());
        self.write_atomic(&data)?;
        Ok(true)
    }

    fn write_atomic(&self, data: &ProgressFile) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(data).map_err(io::Error::other)?;
        crate::atomic_file::replace(&self.path, &json)
    }
}

/// Computes a stable book key from a local file path (canonicalized when possible).
pub fn book_key_for_path(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved.to_string_lossy().into_owned()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sepia_{name}_{}.json", std::process::id()))
    }

    #[test]
    fn failed_replacement_does_not_leave_a_temporary_progress_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("progress.json");
        fs::create_dir(&path).unwrap();
        let store = JsonProgressStore::new(&path);
        assert!(store.write_atomic(&ProgressFile::default()).is_err());
        assert!(path.is_dir());
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn concurrent_progress_writers_preserve_each_others_books() {
        let path = test_path("shared_progress");
        let start = Barrier::new(2);
        std::thread::scope(|threads| {
            for window in ["left", "right"] {
                let store = JsonProgressStore::new(&path);
                let start = &start;
                threads.spawn(move || {
                    start.wait();
                    for n in 0..16 {
                        let key = format!("{window}-{n}");
                        let anchor = ReadingAnchor::start_of(&key);
                        let saved = store.save_anchor(&key, window, anchor).unwrap();
                        assert_eq!(store.get(&key).unwrap(), Some(saved));
                    }
                });
            }
        });
        let saved = JsonProgressStore::new(&path).load_all().unwrap();
        assert_eq!(saved.books.len(), 32);
        fs::remove_file(&path).unwrap();
        fs::remove_file(path.with_added_extension("lock")).unwrap();
    }

    #[test]
    fn unavailable_write_lock_preserves_progress_and_does_not_block_reads() {
        let path = test_path("unavailable_progress_lock");
        let store = JsonProgressStore::new(&path);
        let lock = path.with_added_extension("lock");
        let original = serde_json::to_vec(&ProgressFile::default()).unwrap();
        fs::write(&path, &original).unwrap();
        fs::create_dir(&lock).unwrap();
        let anchor = ReadingAnchor::start_of("chapter");
        assert!(store.save_anchor("book", "Title", anchor.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(store.get("book").unwrap().is_none());
        fs::remove_dir(&lock).unwrap();
        store.save_anchor("book", "Title", anchor.clone()).unwrap();
        assert_eq!(store.get("book").unwrap().unwrap().anchor, anchor);
        fs::remove_file(&path).unwrap();
        fs::remove_file(lock).unwrap();
    }

    #[test]
    fn saving_preserves_unreadable_or_incompatible_progress() {
        let path = test_path("bad_progress");
        let store = JsonProgressStore::new(&path);
        for contents in [
            r#"{"schema_version":1,"books":{"other":"#,
            r#"{"schema_version":999,"books":{},"other_data":42}"#,
        ] {
            fs::write(&path, contents).unwrap();
            let error = store
                .save_anchor("test", "Test", ReadingAnchor::start_of("first"))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
        fs::remove_file(&path).unwrap();
        fs::remove_file(path.with_added_extension("lock")).unwrap();
    }
}
