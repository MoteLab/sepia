use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

/// One opened book with an independent logical cursor per reader.
///
/// Reopening a path could select a different edition. File::try_clone would
/// retain the edition but share the seek position with the fingerprint worker.
#[derive(Clone, Debug)]
pub struct BookFile {
    file: Arc<File>,
    position: u64,
}

impl BookFile {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            file: Arc::new(File::open(path)?),
            position: 0,
        })
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }
}

impl Read for BookFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        let count = std::os::unix::fs::FileExt::read_at(&*self.file, buffer, self.position)?;
        #[cfg(windows)]
        let count = std::os::windows::fs::FileExt::seek_read(&*self.file, buffer, self.position)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for BookFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.metadata()?.len().checked_add_signed(delta),
        };
        self.position = position
            .filter(|&offset| offset <= i64::MAX as u64)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.position)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_seek_and_read_independently_on_one_handle() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let expected = include_bytes!("../Cargo.toml");
        let mut archive = BookFile::open(path).unwrap();
        archive.seek(SeekFrom::Start(13)).unwrap();
        let mut hash = archive.clone();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(hash.stream_position().unwrap(), 13);
                let mut all = Vec::new();
                hash.rewind().unwrap();
                hash.read_to_end(&mut all).unwrap();
                assert_eq!(all, expected);
            });
            assert!(archive.seek(SeekFrom::Current(-14)).is_err());
            assert_eq!(archive.stream_position().unwrap(), 13);
            let mut part = [0; 7];
            archive.read_exact(&mut part).unwrap();
            assert_eq!(part, expected[13..20]);
            archive.seek(SeekFrom::End(-7)).unwrap();
            archive.read_exact(&mut part).unwrap();
            assert_eq!(part, expected[expected.len() - 7..]);
        });
    }
}
