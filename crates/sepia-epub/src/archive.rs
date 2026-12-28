use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use sepia_core::{BookError, BookFile, ResourceLimitKind};
use zip::ZipArchive;

use crate::limits::{ResourceLimits, normalize_archive_root_path, read_bounded_with_hint};

// Local headers are short and can be separated by megabytes of compressed
// data. Coalesce nearby reads without pulling in 8 KiB for every distant one.
const ZIP_READ_AHEAD: usize = 256;

enum ArchiveReader {
    File(BufReader<BookFile>),
    Memory(Cursor<Vec<u8>>),
}

impl Read for ArchiveReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            ArchiveReader::File(f) => f.read(buf),
            ArchiveReader::Memory(c) => c.read(buf),
        }
    }
}

impl Seek for ArchiveReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            ArchiveReader::File(f) => {
                // zip seeks to each local header and then to its data. A
                // regular absolute seek discards even a still-useful buffer.
                if let SeekFrom::Start(target) = pos
                    && let Some(delta) = target.checked_signed_diff(f.stream_position()?)
                {
                    f.seek_relative(delta)?;
                    return Ok(target);
                }
                f.seek(pos)
            }
            ArchiveReader::Memory(c) => c.seek(pos),
        }
    }

    fn stream_position(&mut self) -> std::io::Result<u64> {
        match self {
            ArchiveReader::File(f) => f.stream_position(),
            ArchiveReader::Memory(c) => c.stream_position(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EntryMeta {
    zip_index: usize,
    uncompressed_size: u64,
}

/// Thread-safe, on-demand ZIP archive reader with entry index, decompression accounting,
/// and strict resource limits.
pub struct EpubArchive {
    archive: Mutex<ZipArchive<ArchiveReader>>,
    entries: HashMap<String, EntryMeta>,
    entries_lower: HashMap<String, EntryMeta>,
    limits: ResourceLimits,
    total_decompressed: AtomicU64,
}

impl EpubArchive {
    pub fn open_file(path: &Path, limits: ResourceLimits) -> Result<Self, BookError> {
        Self::from_file(BookFile::open(path)?, limits)
    }

    pub(crate) fn from_file(mut file: BookFile, limits: ResourceLimits) -> Result<Self, BookError> {
        file.rewind()?;
        Self::from_reader(
            ArchiveReader::File(BufReader::with_capacity(ZIP_READ_AHEAD, file)),
            limits,
        )
    }

    pub fn open_bytes(bytes: Vec<u8>, limits: ResourceLimits) -> Result<Self, BookError> {
        Self::from_reader(ArchiveReader::Memory(Cursor::new(bytes)), limits)
    }

    fn from_reader(reader: ArchiveReader, limits: ResourceLimits) -> Result<Self, BookError> {
        let mut archive = ZipArchive::new(reader)
            .map_err(|e| BookError::InvalidArchive(format!("failed to open ZIP archive: {e}")))?;

        // zip exposes only the deduplicated length, so the entry limit cannot
        // be verified for archives containing repeated central directory names.
        if archive.has_duplicate_names() {
            return Err(BookError::InvalidArchive(
                "duplicate ZIP central directory names".into(),
            ));
        }
        let count = archive.len();
        if count > limits.max_zip_entries {
            return Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::ZipEntryCount,
                limit: limits.max_zip_entries as u64,
                actual: Some(count as u64),
                context: "ZIP central directory".to_string(),
            });
        }

        let mut entries = HashMap::with_capacity(count);
        let mut entries_lower = HashMap::with_capacity(count);

        for idx in 0..count {
            let file = archive
                .by_index_raw(idx)
                .map_err(|e| BookError::InvalidArchive(format!("invalid ZIP entry {idx}: {e}")))?;
            if file.is_dir() {
                continue;
            }
            let raw_name = file.name().map_err(|e| {
                BookError::InvalidArchive(format!("invalid ZIP entry name {idx}: {e}"))
            })?;
            let size = file.size();

            if let Ok(norm) = normalize_archive_root_path(&raw_name) {
                let meta = EntryMeta {
                    zip_index: idx,
                    uncompressed_size: size,
                };
                entries_lower
                    .entry(norm.to_ascii_lowercase())
                    .or_insert(meta);
                entries.insert(norm, meta);
            }
        }

        Ok(Self {
            archive: Mutex::new(archive),
            entries,
            entries_lower,
            limits,
            total_decompressed: AtomicU64::new(0),
        })
    }

    pub fn limits(&self) -> ResourceLimits {
        self.limits
    }

    pub fn total_decompressed_bytes(&self) -> u64 {
        self.total_decompressed.load(Ordering::Relaxed)
    }

    /// Zero-decompression uncompressed byte size lookup from ZIP central directory.
    pub fn uncompressed_size(&self, normalized_path: &str) -> Option<u64> {
        self.lookup(normalized_path).map(|m| m.uncompressed_size)
    }

    pub fn contains(&self, normalized_path: &str) -> bool {
        self.lookup(normalized_path).is_some()
    }

    fn lookup(&self, normalized_path: &str) -> Option<EntryMeta> {
        self.entries
            .get(normalized_path)
            .or_else(|| {
                self.entries_lower
                    .get(&normalized_path.to_ascii_lowercase())
            })
            .copied()
    }

    pub fn read_xhtml(&self, path: &str) -> Result<Vec<u8>, BookError> {
        self.read_xhtml_with_budget(path, self.limits.max_total_decompressed_bytes)
    }

    pub(crate) fn read_xhtml_with_budget(
        &self,
        path: &str,
        max_total: u64,
    ) -> Result<Vec<u8>, BookError> {
        self.read_entry_bounded(
            path,
            self.limits.max_xhtml_bytes,
            ResourceLimitKind::XhtmlBytes,
            max_total,
        )
    }

    pub fn read_resource(&self, path: &str) -> Result<Vec<u8>, BookError> {
        self.read_resource_with_budget(path, self.limits.max_total_decompressed_bytes)
    }

    pub(crate) fn read_resource_with_budget(
        &self,
        path: &str,
        max_total: u64,
    ) -> Result<Vec<u8>, BookError> {
        self.read_entry_bounded(
            path,
            self.limits.max_resource_bytes,
            ResourceLimitKind::ResourceBytes,
            max_total,
        )
    }

    fn read_entry_bounded(
        &self,
        raw_path: &str,
        single_limit: u64,
        kind: ResourceLimitKind,
        max_total: u64,
    ) -> Result<Vec<u8>, BookError> {
        let normalized = normalize_archive_root_path(raw_path)?;
        let meta = self
            .lookup(&normalized)
            .ok_or_else(|| BookError::NotFound(normalized.clone()))?;

        let mut guard = self
            .archive
            .lock()
            .map_err(|_| BookError::InvalidArchive("archive lock poisoned".into()))?;
        // Check under the archive lock, including linked stylesheets. A
        // speculative read that won't fit must not charge even one buffer.
        let max_total = max_total.min(self.limits.max_total_decompressed_bytes);
        let projected = self
            .total_decompressed_bytes()
            .saturating_add(meta.uncompressed_size);
        if max_total < self.limits.max_total_decompressed_bytes && projected > max_total {
            return Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::TotalDecompressedBytes,
                limit: max_total,
                actual: Some(projected),
                context: normalized,
            });
        }
        let file = guard
            .by_index(meta.zip_index)
            .map_err(|e| BookError::InvalidArchive(format!("cannot read {normalized}: {e}")))?;

        read_bounded_with_hint(
            file,
            single_limit,
            kind,
            &self.total_decompressed,
            max_total,
            &normalized,
            meta.uncompressed_size.min(usize::MAX as u64) as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_seeks_across_and_within_the_read_buffer_return_the_right_bytes() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/archive.rs");
        let expected = std::fs::read(&path).unwrap();
        let file = BookFile::open(path).unwrap();
        let mut reader = ArchiveReader::File(BufReader::with_capacity(ZIP_READ_AHEAD, file));
        let mut chunk = [0; 30];
        for offset in [0, 80, 15, 254, 603, 861, 700, 20, expected.len() - 30] {
            let position = reader.seek(SeekFrom::Start(offset as u64)).unwrap();
            assert_eq!(position, offset as u64);
            reader.read_exact(&mut chunk).unwrap();
            let end = offset + chunk.len();
            assert_eq!(chunk, expected[offset..end]);
            assert_eq!(reader.stream_position().unwrap(), end as u64);
        }
        assert_eq!(reader.read(&mut chunk).unwrap(), 0);
        reader.rewind().unwrap();
        reader.read_exact(&mut chunk).unwrap();
        assert_eq!(chunk, expected[..chunk.len()]);
    }
}
