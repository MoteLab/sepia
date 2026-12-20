//! Merge only this window's edits into the latest on-disk preferences.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use serde::{Serialize, de::DeserializeOwned};
use toml::Value;

pub fn read<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    toml::from_str(&fs::read_to_string(path)?).map_err(io::Error::other)
}

fn merge(disk: &mut Value, original: &Value, edited: Value) {
    if original == &edited {
        return;
    }
    if let (Value::Table(current), Value::Table(before), Value::Table(after)) =
        (&mut *disk, original, &edited)
    {
        for (key, value) in after {
            if let (Some(prev), Some(slot)) = (before.get(key), current.get_mut(key)) {
                merge(slot, prev, value.clone());
            } else if before.get(key) != Some(value) {
                current.insert(key.clone(), value.clone());
            }
        }
    } else {
        *disk = edited;
    }
}

/// Keep the lock on a stable sibling: the destination itself is replaced.
pub fn save<T: Serialize + DeserializeOwned>(
    path: &Path,
    original: &T,
    edited: &T,
) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let before = Value::try_from(original).map_err(io::Error::other)?;
    let after = Value::try_from(edited).map_err(io::Error::other)?;
    let mut disk: Value = match read(path) {
        Ok(value) => value,
        Err(e) if e.kind() == io::ErrorKind::NotFound => before.clone(),
        Err(e) => return Err(e),
    };
    let _: T = disk.clone().try_into().map_err(io::Error::other)?;
    merge(&mut disk, &before, after);
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(
        toml::to_string_pretty(&disk)
            .map_err(io::Error::other)?
            .as_bytes(),
    )?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
