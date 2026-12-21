use std::path::{Path, PathBuf};
use std::sync::Arc;

use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{FontContext, LayoutContext};
use sepia_core::TypographyConfig;

use crate::LayoutEngine;

#[derive(Debug, Clone)]
pub struct LoadedFontInfo {
    pub file_name: String,
    pub byte_len: usize,
    pub registered_families: Vec<String>,
}

impl LayoutEngine {
    /// Creates a `LayoutEngine` eagerly loading all bundled fonts from `font_dir` (if present)
    /// while keeping system font discovery enabled for fallback coverage (e.g. rare CJK).
    pub fn new(font_dir: Option<&Path>) -> Self {
        let mut engine = Self::new_lazy(font_dir);
        engine.load_pending(|_| true);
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
            self.load_pending(|_| true);
            return self.font_cx.collection.family_id(name).is_some();
        }
        false
    }

    pub(crate) fn ensure_fonts(
        &mut self,
        typography: &TypographyConfig,
        latin: bool,
        cjk: bool,
        italic: bool,
        mono: bool,
    ) {
        if !(latin || cjk || mono) {
            return;
        }
        self.load_pending(|path| {
            // Only defer known bundled faces. An arbitrary filename cannot tell
            // us which family a user-supplied font or collection contains.
            let family = match path.file_name().and_then(|s| s.to_str()) {
                Some("LXGWWenKaiGBScreen.ttf") => "LXGW WenKai GB Screen",
                Some("JetBrainsMono-Regular.ttf" | "JetBrainsMono-Bold.ttf") => "JetBrains Mono",
                Some("Literata[opsz,wght].ttf") => "Literata",
                Some("Literata-Italic[opsz,wght].ttf") if italic => "Literata",
                Some("Literata-Italic[opsz,wght].ttf") => return false,
                _ => return true,
            };
            // Mixed CJK paragraphs also style Latin runs with the Latin stack.
            ((latin || cjk) && family.eq_ignore_ascii_case(&typography.latin_font))
                || (cjk && family.eq_ignore_ascii_case(&typography.cjk_font))
                || (mono && family.eq_ignore_ascii_case(&typography.mono_font))
        });
    }

    fn load_pending(&mut self, needed: impl Fn(&Path) -> bool) {
        self.pending_fonts.retain(|path| {
            if !needed(path) {
                return true;
            }
            if let Some(info) = register_font_file(&mut self.font_cx.collection, path) {
                self.loaded_fonts.push(info);
            }
            false
        });
    }
}

fn scan_font_dir(dir: &Path) -> Vec<PathBuf> {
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
