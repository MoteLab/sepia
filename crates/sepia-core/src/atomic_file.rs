//! Settings and JSON progress share the same read, merge and replace discipline.
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn directory(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Hold a stable sibling from before the read until replacement finishes.
/// A slow writer in another window must not prevent a retry or explicit exit.
pub fn lock(path: &Path) -> io::Result<File> {
    fs::create_dir_all(directory(path))?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) => {
                // A burst of durable replacements can take several hundred
                // milliseconds on Windows. Wait off the UI thread, but keep
                // a stalled writer bounded so the user can retry or exit.
                if started.elapsed() >= Duration::from_secs(1) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// Stage the entire write on the destination volume. The temporary file is
/// removed on errors, including an out-of-space failure before the rename.
pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(directory(path))?;
    tmp.write_all(contents)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
