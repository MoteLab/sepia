//! Platform application data and configuration directories.
//!
//! On Windows, `ProjectDirs::from("io", "sepia", "Sepia")` nested an extra
//! organization directory (`%LOCALAPPDATA%\sepia\Sepia\data` and
//! `%APPDATA%\sepia\Sepia\config`). Use a single `Sepia` root on Windows and
//! migrate legacy directories atomically on first launch when present.

#[cfg(any(windows, test))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use directories::ProjectDirs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppDirs {
    pub data_local_dir: PathBuf,
    pub config_dir: PathBuf,
}

pub(crate) fn app_dirs() -> Option<&'static AppDirs> {
    static DIRS: OnceLock<Option<AppDirs>> = OnceLock::new();
    DIRS.get_or_init(resolve_app_dirs).as_ref()
}

fn resolve_app_dirs() -> Option<AppDirs> {
    #[cfg(windows)]
    {
        let current = ProjectDirs::from("", "", "Sepia")?;
        if let Some(legacy) = ProjectDirs::from("io", "sepia", "Sepia") {
            migrate_legacy_dir(legacy.data_local_dir(), current.data_local_dir());
            migrate_legacy_dir(legacy.config_dir(), current.config_dir());
        }
        Some(AppDirs {
            data_local_dir: current.data_local_dir().to_owned(),
            config_dir: current.config_dir().to_owned(),
        })
    }
    #[cfg(not(windows))]
    {
        let dirs = ProjectDirs::from("io", "sepia", "Sepia")?;
        Some(AppDirs {
            data_local_dir: dirs.data_local_dir().to_owned(),
            config_dir: dirs.config_dir().to_owned(),
        })
    }
}

#[cfg(any(windows, test))]
fn migrate_legacy_dir(legacy: &Path, target: &Path) {
    if legacy == target || target.exists() || !legacy.is_dir() {
        return;
    }
    if let Some(parent) = target.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if std::fs::rename(legacy, target).is_ok()
        && let Some(legacy_parent) = legacy.parent()
    {
        let _ = std::fs::remove_dir(legacy_parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_nested_windows_dir_without_overwriting_target() {
        let root = tempfile::tempdir().unwrap();
        let legacy_data = root.path().join("sepia").join("Sepia").join("data");
        let target_data = root.path().join("sepia").join("data");
        std::fs::create_dir_all(&legacy_data).unwrap();
        std::fs::write(legacy_data.join("library.db"), b"sqlite").unwrap();

        migrate_legacy_dir(&legacy_data, &target_data);

        assert_eq!(
            std::fs::read(target_data.join("library.db")).unwrap(),
            b"sqlite"
        );
        assert!(!legacy_data.exists());
        assert!(!root.path().join("sepia").join("Sepia").exists());

        // Never overwrite an existing target directory if a legacy path reappears.
        std::fs::create_dir_all(&legacy_data).unwrap();
        std::fs::write(legacy_data.join("library.db"), b"old").unwrap();
        migrate_legacy_dir(&legacy_data, &target_data);
        assert_eq!(
            std::fs::read(target_data.join("library.db")).unwrap(),
            b"sqlite"
        );
        assert!(legacy_data.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_dirs_omit_duplicate_sepia_nesting() {
        let dirs = ProjectDirs::from("", "", "Sepia").unwrap();
        assert_eq!(dirs.project_path(), Path::new("Sepia"));
        assert!(
            dirs.data_local_dir()
                .ends_with(Path::new("Sepia").join("data"))
        );
        assert!(
            dirs.config_dir()
                .ends_with(Path::new("Sepia").join("config"))
        );
    }
}
