//! A quick match is a hint for the first frame, never a key for writes.
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use blake3::{Hash, Hasher};
use sepia_core::{BookFile, book_key_for_path};

const EDGE: usize = 64 * 1024;

#[derive(Clone)]
pub struct Probe {
    file: BookFile,
    size: u64,
    modified: Option<SystemTime>,
    pub(crate) path: String,
    pub(crate) quick: Hash,
}

pub struct Verified {
    pub(crate) path: String,
    pub(crate) quick: Hash,
    pub(crate) full: Hash,
}

impl Probe {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_file(path, BookFile::open(path)?)
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Fingerprint the same opened file as the parser, even if the original
    /// path has been replaced while the book was being prepared.
    pub fn from_file(path: &Path, mut file: BookFile) -> io::Result<Self> {
        file.rewind()?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        let mut hash = Hasher::new();
        hash.update(&size.to_le_bytes());
        let mut edge = vec![0; size.min(EDGE as u64) as usize];
        file.read_exact(&mut edge)?;
        hash.update(&edge);
        if size > EDGE as u64 {
            file.seek(SeekFrom::End(-(EDGE as i64)))?;
            file.read_exact(&mut edge)?;
            hash.update(&edge);
        }
        Ok(Self {
            file,
            size,
            modified: metadata.modified().ok(),
            path: book_key_for_path(path),
            quick: hash.finalize(),
        })
    }

    /// Stream on the background worker using the same open handle as the probe.
    pub fn verify(&mut self) -> io::Result<Verified> {
        self.file.rewind()?;
        let mut hash = Hasher::new();
        let mut buf = vec![0; self.size.min(256 * 1024) as usize];
        let mut remaining = self.size;
        while remaining != 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            self.file.read_exact(&mut buf[..len])?;
            hash.update(&buf[..len]);
            remaining -= len as u64;
        }
        let metadata = self.file.metadata()?;
        if metadata.len() != self.size || metadata.modified().ok() != self.modified {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "EPUB changed while reading",
            ));
        }
        Ok(Verified {
            path: self.path.clone(),
            quick: self.quick,
            full: hash.finalize(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn replacing_a_path_does_not_mix_the_book_and_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.epub");
        let mut first = vec![3; 5 * EDGE];
        first[2 * EDGE] = 8;
        fs::write(&path, &first).unwrap();
        let mut book = BookFile::open(&path).unwrap();
        book.seek(SeekFrom::Start(2 * EDGE as u64)).unwrap();

        fs::rename(&path, dir.path().join("first.epub")).unwrap();
        let mut second = first.clone();
        second[2 * EDGE] = 9;
        fs::write(&path, &second).unwrap();
        let mut probe = Probe::from_file(&path, book.clone()).unwrap();
        assert_eq!(probe.path(), book_key_for_path(&path));
        let newer = Probe::open(&path).unwrap().verify().unwrap();
        assert_eq!(probe.quick, newer.quick);
        let mut retry = probe.clone();
        std::thread::scope(|scope| {
            let saved = scope.spawn(|| probe.verify().unwrap());
            let mut content = vec![0; EDGE];
            book.read_exact(&mut content).unwrap();
            assert_eq!(content, first[2 * EDGE..3 * EDGE]);
            let saved = saved.join().unwrap();
            assert_eq!(saved.full, blake3::hash(&first));
            assert_ne!(saved.full, newer.full);
            assert_eq!(saved.full, retry.verify().unwrap().full);
        });
    }

    #[test]
    fn in_place_changes_after_the_probe_abort_verification() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.epub");
        fs::write(&path, b"first").unwrap();
        let mut probe = Probe::open(&path).unwrap();
        fs::write(&path, b"longer second edition").unwrap();
        assert!(matches!(probe.verify(), Err(e) if e.kind() == io::ErrorKind::InvalidData));
    }
}
