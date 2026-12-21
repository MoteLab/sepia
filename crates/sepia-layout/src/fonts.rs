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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FontRole {
    Cjk,
    LatinRegular,
    LatinItalic,
    Mono,
    Other,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingFont {
    path: PathBuf,
    role: FontRole,
}

impl LayoutEngine {
    /// Creates a `LayoutEngine` eagerly loading all bundled fonts from `font_dir` (if present)
    /// while keeping system font discovery enabled for fallback coverage (e.g. rare CJK).
    pub fn new(font_dir: Option<&Path>) -> Self {
        let mut engine = Self::new_lazy(font_dir);
        engine.load_all_pending();
        engine
    }

    /// Creates a `LayoutEngine` that discovers bundled fonts in `font_dir` without reading
    /// their bytes from disk until a text block actually requires each font role.
    pub fn new_lazy(font_dir: Option<&Path>) -> Self {
        let collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        let pending_fonts = font_dir.map(scan_font_dir).unwrap_or_default();

        Self {
            font_cx: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layout_cx: LayoutContext::new(),
            loaded_fonts: Vec::new(),
            pending_fonts,
            #[cfg(test)]
            text_passes: Default::default(),
        }
    }

    pub fn loaded_fonts(&self) -> &[LoadedFontInfo] {
        &self.loaded_fonts
    }

    pub fn has_family(&mut self, name: &str) -> bool {
        if self.font_cx.collection.family_id(name).is_some() {
            return true;
        }
        if !self.pending_fonts.is_empty() {
            self.load_all_pending();
            return self.font_cx.collection.family_id(name).is_some();
        }
        false
    }

    pub(crate) fn ensure_fonts(&mut self, latin: bool, cjk: bool, italic: bool, mono: bool) {
        if self.pending_fonts.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        let pending = std::mem::take(&mut self.pending_fonts);
        for font in pending {
            let needed = match font.role {
                FontRole::LatinRegular => latin || cjk,
                FontRole::Cjk => cjk,
                FontRole::LatinItalic => italic,
                FontRole::Mono => mono,
                FontRole::Other => latin || cjk || italic || mono,
            };
            if needed {
                if let Some(info) = register_font_file(&mut self.font_cx.collection, &font.path) {
                    self.loaded_fonts.push(info);
                }
            } else {
                remaining.push(font);
            }
        }
        self.pending_fonts = remaining;
    }

    fn load_all_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending_fonts);
        for font in pending {
            if let Some(info) = register_font_file(&mut self.font_cx.collection, &font.path) {
                self.loaded_fonts.push(info);
            }
        }
    }
}

fn classify_font_role(path: &Path) -> FontRole {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem.contains("wenkai")
        || stem.contains("cjk")
        || stem.contains("han")
        || stem.contains("song")
        || stem.contains("hei")
        || stem.contains("kai")
        || stem.contains("yahei")
    {
        FontRole::Cjk
    } else if stem.contains("mono") || stem.contains("code") || stem.contains("consol") {
        FontRole::Mono
    } else if stem.contains("italic") || stem.contains("oblique") {
        FontRole::LatinItalic
    } else if stem.contains("literata") || stem.contains("serif") || stem.contains("sans") {
        FontRole::LatinRegular
    } else {
        FontRole::Other
    }
}

fn scan_font_dir(dir: &Path) -> Vec<PendingFont> {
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
    paths
        .into_iter()
        .map(|path| {
            let role = classify_font_role(&path);
            PendingFont { path, role }
        })
        .collect()
}

fn register_font_file(collection: &mut Collection, path: &Path) -> Option<LoadedFontInfo> {
    let bytes = std::fs::read(path).ok()?;
    let byte_len = bytes.len();
    let registered = collection.register_fonts(Blob::new(Arc::new(bytes)), None);
    let families: Vec<String> = registered
        .iter()
        .filter_map(|(id, _)| collection.family_name(*id).map(str::to_owned))
        .collect();
    Some(LoadedFontInfo {
        file_name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        byte_len,
        registered_families: families,
    })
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
