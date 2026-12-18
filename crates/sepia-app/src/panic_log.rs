use std::env::consts::{ARCH, OS};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::panic::{self, Location};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use directories::ProjectDirs;

const MAX_BYTES: u64 = 64 * 1024;

pub(super) fn install() {
    if let Some(dirs) = ProjectDirs::from("io", "sepia", "Sepia") {
        install_in(dirs.data_local_dir().join("logs"));
    }
}

fn install_in(directory: PathBuf) {
    let previous = panic::take_hook();
    // Serialize rotation and append, but never hold the lock across another hook.
    let directory = Mutex::new(directory);
    panic::set_hook(Box::new(move |info| {
        if let Ok(dir) = directory.lock() {
            let _ = append(&dir, info.location());
        }
        previous(info);
    }));
}

fn source_name(path: &str) -> &str {
    // Build paths can use either separator, including when cross-compiling.
    path.rsplit(['/', '\\'])
        .next()
        .filter(|name| name.ends_with(".rs") && !name.contains(['\n', '\r', ':']))
        .unwrap_or("unknown")
}

fn append(dir: &Path, location: Option<&Location<'_>>) -> io::Result<()> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (file, line, column) = location.map_or(("unknown", 0, 0), |loc| {
        (source_name(loc.file()), loc.line(), loc.column())
    });
    // The panic payload and even thread names can contain book data.
    let record = format!(
        "unix_s={timestamp} version={} platform={OS}-{ARCH} thread={:?} source={file}:{line}:{column}\n",
        env!("CARGO_PKG_VERSION"),
        thread::current().id(),
    );

    fs::create_dir_all(dir)?;
    let path = dir.join("panic.log");
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if !meta.is_file() {
            return Ok(());
        }
        if meta.len().saturating_add(record.len() as u64) > MAX_BYTES {
            fs::rename(&path, dir.join("panic.log.1"))?;
        }
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(record.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn source_name_strips_cross_platform_paths() {
        assert_eq!(source_name(r"C:\private\src\worker.rs"), "worker.rs");
        assert_eq!(source_name("/private/src/main.rs"), "main.rs");
        assert_eq!(source_name("private.epub"), "unknown");
    }

    #[test]
    fn rotation_keeps_one_previous_file() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("panic.log");
        let backup = temp.path().join("panic.log.1");
        for &byte in b"ab" {
            let old = vec![byte; MAX_BYTES as usize - 1];
            fs::write(&current, &old).unwrap();
            append(temp.path(), None).unwrap();
            assert_eq!(fs::read(&backup).unwrap(), old);
            assert_eq!(fs::read_to_string(&current).unwrap().lines().count(), 1);
        }
        assert_eq!(temp.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn gui_hook_preserves_previous_hook_on_success_and_failure() {
        // A child process keeps the process-wide hook isolated from parallel tests.
        const CHILD: &str = "SEPIA_TEST_PANIC_HOOK";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--nocapture", "panic_log::tests::gui_hook_"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stderr}");
            assert_eq!(stderr.matches("private payload").count(), 2);
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        install_in(dir.clone());
        // Blocking directory creation also works on Windows and as root.
        fs::write(&dir, "untouched").unwrap();
        assert!(panic::catch_unwind(|| panic!("private payload")).is_err());
        assert_eq!(fs::read_to_string(&dir).unwrap(), "untouched");
        fs::rename(&dir, temp.path().join("blocker")).unwrap();

        let worker = thread::Builder::new()
            .name("private thread".into())
            .spawn(|| panic!("private payload"))
            .unwrap();
        let id = worker.thread().id();
        assert!(worker.join().is_err());
        let log = fs::read_to_string(dir.join("panic.log")).unwrap();
        assert!(log.contains(concat!("version=", env!("CARGO_PKG_VERSION"))));
        assert!(log.contains(&format!(
            "platform={OS}-{ARCH} thread={id:?} source=panic_log.rs:"
        )));
        assert!(!log.contains("private"));
        assert!(!log.contains(['/', '\\']));
    }
}
