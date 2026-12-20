//! A quick match is a hint for the first frame, never a key for writes.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use blake3::{Hash, Hasher};
use sepia_core::book_key_for_path;

const EDGE: usize = 64 * 1024;

pub struct Probe {
    file: File,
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
        let mut file = File::open(path)?;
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
        let mut buf = vec![0; 256 * 1024];
        let mut remaining = self.size;
        while remaining != 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            self.file.read_exact(&mut buf[..len])?;
            hash.update(&buf[..len]);
            remaining -= len as u64;
        }
        let metadata = self.file.metadata()?;
        if metadata.len() != self.size || metadata.modified().ok() != self.modified {
            return Err(io::Error::other("EPUB changed while reading"));
        }
        Ok(Verified {
            path: self.path.clone(),
            quick: self.quick,
            full: hash.finalize(),
        })
    }
}
