use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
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

/// Lightweight JSON progress store for v0.1 validation of `ReadingAnchor` persistence
/// across restarts, window resizes, combining characters, Emoji, and virtual chunks.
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
        let book_key = book_key.into();
        let mut data = self.load_all()?;
        let entry = SavedBookProgress {
            book_key: book_key.clone(),
            title: title.into(),
            document_model_version: DOCUMENT_MODEL_VERSION,
            text_normalization_version: TEXT_NORMALIZATION_VERSION,
            anchor,
            updated_at_unix_ms: now_unix_ms(),
        };
        data.books.insert(book_key, entry.clone());
        self.write_atomic(&data)?;
        Ok(entry)
    }

    fn write_atomic(&self, data: &ProgressFile) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(data).map_err(std::io::Error::other)?;

        let tmp_name = format!(
            ".{}.tmp.{}",
            self.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("progress.json"),
            std::process::id()
        );
        let tmp_path = self.path.with_file_name(tmp_name);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, &self.path)?;
        Ok(())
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

    #[test]
    fn saving_preserves_unreadable_or_incompatible_progress() {
        let path =
            std::env::temp_dir().join(format!("sepia_bad_progress_{}.json", std::process::id()));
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
        fs::remove_file(path).unwrap();
    }
}
