use std::path::{Path, PathBuf};
use std::sync::Arc;

use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{FontContext, LayoutContext};

use crate::LayoutEngine;

#[derive(Debug, Clone)]
pub struct LoadedFontInfo {
    pub file_name: String,
    pub byte_len: usize,
    pub registered_families: Vec<String>,
}

impl LayoutEngine {
    /// Creates a `LayoutEngine` loading bundled fonts from `font_dir` (if present)
    /// while keeping system font discovery enabled for fallback coverage (e.g. rare CJK).
    pub fn new(font_dir: Option<&Path>) -> Self {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        let mut loaded_fonts = Vec::new();

        if let Some(dir) = font_dir {
            loaded_fonts = register_font_dir(&mut collection, dir);
        }

        Self {
            font_cx: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layout_cx: LayoutContext::new(),
            loaded_fonts,
            #[cfg(test)]
            text_passes: Default::default(),
        }
    }

    pub fn loaded_fonts(&self) -> &[LoadedFontInfo] {
        &self.loaded_fonts
    }

    pub fn has_family(&mut self, name: &str) -> bool {
        self.font_cx.collection.family_id(name).is_some()
    }
}

fn register_font_dir(collection: &mut Collection, dir: &Path) -> Vec<LoadedFontInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "ttf" | "otf" | "ttc" | "otc"
                    )
                })
        })
        .collect();
    paths.sort();

    let mut loaded = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let byte_len = bytes.len();
        let registered = collection.register_fonts(Blob::new(Arc::new(bytes)), None);
        let families: Vec<String> = registered
            .iter()
            .filter_map(|(id, _)| collection.family_name(*id).map(str::to_owned))
            .collect();
        loaded.push(LoadedFontInfo {
            file_name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            byte_len,
            registered_families: families,
        });
    }
    loaded
}

/// Discovers `assets/fonts` next to the executable first (for installed bundles),
/// then from the current directory and executable ancestors (for workspace runs).
pub fn discover_font_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("assets/fonts"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("assets/fonts"));
        for anc in cwd.ancestors().skip(1).take(4) {
            candidates.push(anc.join("assets/fonts"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(2).take(3) {
            candidates.push(anc.join("assets/fonts"));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}
