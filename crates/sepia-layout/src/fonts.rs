use std::path::{Path, PathBuf};
use std::sync::Arc;

use parley::fontique::{
    Blob, Collection, CollectionOptions, Script, SourceCache, SourceId, SourceInfo, SourceKind,
};
use parley::{FontContext, GenericFamily, LayoutContext};
use sepia_core::TypographyConfig;

use crate::LayoutEngine;

pub(super) const BUNDLED_HAN: &str = "LXGW WenKai GB Screen";
const DEVANAGARI_FILE: &str = "NotoSansDevanagari-Regular.ttf";
const SYMBOLS_FILE: &str = "NotoSansSymbols2-Regular.ttf";
const DEVANAGARI: &str = "Noto Sans Devanagari";
const SYMBOLS: &str = "Noto Sans Symbols2";

#[derive(Default)]
pub(super) struct FontNeeds {
    pub latin: bool,
    pub cjk: bool,
    pub italic: bool,
    pub mono: bool,
    pub devanagari: bool,
    pub symbols: bool,
}

fn bundled_family(file: &str) -> Option<&'static str> {
    match file {
        "LXGWWenKaiGBScreen.ttf" => Some(BUNDLED_HAN),
        "JetBrainsMono-Regular.ttf" | "JetBrainsMono-Bold.ttf" => Some("JetBrains Mono"),
        "Literata[opsz,wght].ttf" | "Literata-Italic[opsz,wght].ttf" => Some("Literata"),
        DEVANAGARI_FILE => Some(DEVANAGARI),
        SYMBOLS_FILE => Some(SYMBOLS),
        _ => None,
    }
}

// Fontconfig can return a Latin-only family even for a Han fallback request.
// Verify coverage before relying on it on machines without CJK fonts.
fn system_han(cx: &mut parley::FontContext) -> String {
    let collection = &mut cx.collection;
    let id = collection
        .fallback_families(Script::from_bytes(*b"Hani"))
        .next();
    if let Some(family) = id.and_then(|id| collection.family(id))
        && let Some(font) = family.default_font()
        && let Some(data) = font.load(Some(&mut cx.source_cache))
        && let Some(map) = font.charmap_index().charmap(data.as_ref())
        && map.map('中').is_some_and(|id| id != 0)
    {
        return family.name().to_owned();
    }
    BUNDLED_HAN.to_owned()
}

#[derive(Debug, Clone)]
pub struct LoadedFontInfo {
    pub file_name: String,
    pub byte_len: usize,
    pub registered_families: Vec<String>,
}

impl LayoutEngine {
    /// Preload the primary faces. Supplemental script fonts stay on demand
    /// even for a prewarmed engine.
    pub fn new(font_dir: Option<&Path>) -> Self {
        let mut engine = Self::new_lazy(font_dir);
        engine.load_pending(|file| !matches!(file, DEVANAGARI_FILE | SYMBOLS_FILE));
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
            system_han: None,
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
            self.load_pending(|file| {
                bundled_family(file).is_none_or(|family| name.eq_ignore_ascii_case(family))
            });
            return self.font_cx.collection.family_id(name).is_some();
        }
        false
    }

    pub(super) fn ensure_fonts(&mut self, typography: &TypographyConfig, needs: FontNeeds) {
        if !(needs.latin || needs.cjk || needs.mono) {
            return;
        }
        if needs.cjk && self.system_han.is_none() && typography.cjk_font != BUNDLED_HAN {
            self.system_han = Some(system_han(&mut self.font_cx));
        }
        let use_bundled_han = needs.cjk && self.system_han.as_deref() == Some(BUNDLED_HAN);
        self.load_pending(|file| {
            // Only defer known bundled faces. An arbitrary filename cannot tell
            // us which family a user-supplied font or collection contains.
            let Some(family) = bundled_family(file) else {
                return true;
            };
            match file {
                "Literata-Italic[opsz,wght].ttf" if !needs.italic => return false,
                "LXGWWenKaiGBScreen.ttf" if use_bundled_han => return true,
                DEVANAGARI_FILE if needs.devanagari => return true,
                SYMBOLS_FILE if needs.symbols => return true,
                _ => {}
            }
            // Mixed CJK paragraphs also style Latin runs with the Latin stack.
            ((needs.latin || needs.cjk) && family.eq_ignore_ascii_case(&typography.latin_font))
                || (needs.cjk && family.eq_ignore_ascii_case(&typography.cjk_font))
                || (needs.mono && family.eq_ignore_ascii_case(&typography.mono_font))
                || typography
                    .fallback_fonts
                    .iter()
                    .any(|fallback| family.eq_ignore_ascii_case(fallback))
        });
    }

    fn load_pending(&mut self, needed: impl Fn(&str) -> bool) {
        self.pending_fonts.retain(|path| {
            let file = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if !needed(file) {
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
            p.file_name().is_none_or(|name| name != "SepiaTitles.ttf")
                && p.is_file()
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

fn font_blob(path: &Path) -> Option<Blob<u8>> {
    // Windows prevents truncating a mapped file. On Unix a truncated mapping can
    // fault, so only map fonts installed by root and not writable by other users.
    #[cfg(unix)]
    let can_map = {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.metadata().ok()?;
        metadata.uid() == 0 && metadata.mode() & 0o022 == 0
    };
    #[cfg(not(unix))]
    let can_map = cfg!(windows);

    if can_map {
        let source = SourceInfo::new(SourceId::new(), SourceKind::Path(Arc::from(path)));
        if let Some(blob) = SourceCache::default().get(&source) {
            return Some(blob);
        }
    }
    std::fs::read(path).ok().map(Blob::from)
}

fn register_font_file(collection: &mut Collection, path: &Path) -> Option<LoadedFontInfo> {
    let bytes = font_blob(path)?;
    let byte_len = bytes.len();
    let file_name = path.file_name()?.to_string_lossy().into_owned();
    let registered = collection.register_fonts(bytes, None);
    let mut families = Vec::new();
    for (id, _) in registered {
        let Some(name) = collection.family_name(id).map(str::to_owned) else {
            continue;
        };
        match (file_name.as_str(), name.as_str()) {
            (DEVANAGARI_FILE, DEVANAGARI) => {
                let script = Script::from_bytes(*b"Deva");
                // Fontique only discovers the system script fallback on its
                // first query. Appending before that would replace it.
                let _ = collection.fallback_families(script).next();
                collection.append_fallbacks(script, std::iter::once(id));
            }
            (SYMBOLS_FILE, SYMBOLS) => {
                // Parley tries Emoji after user faces for emoji clusters.
                // Local generic families precede platform ones in Fontique.
                let mut emoji: Vec<_> = collection.generic_families(GenericFamily::Emoji).collect();
                emoji.push(id);
                collection.set_generic_families(GenericFamily::Emoji, emoji.into_iter());
            }
            _ => {}
        }
        families.push(name);
    }
    Some(LoadedFontInfo {
        file_name,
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

/// Enumerate names only when the user opens the font menu. Registering all
/// the font files here would keep fonts in memory just for the picker.
pub fn available_font_families() -> Vec<String> {
    let mut collection = Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    });
    // The names iterator also contains localized aliases, sometimes a
    // dozen per family. Only offer each installed family once.
    let ids: Vec<_> = collection.family_ids().collect();
    let mut names: Vec<_> = ids
        .into_iter()
        .filter_map(|id| collection.family_name(id).map(str::to_owned))
        .filter(|name| !name.starts_with(['.', '@']) && !name.is_empty())
        .collect();
    if let Some(dir) = discover_font_dir() {
        for (path, name) in [
            ("LXGWWenKaiGBScreen.ttf", BUNDLED_HAN),
            ("Literata[opsz,wght].ttf", "Literata"),
            ("JetBrainsMono-Regular.ttf", "JetBrains Mono"),
        ] {
            if dir.join(path).is_file() {
                names.push(name.to_owned());
            }
        }
    }
    names.sort_by_cached_key(|name| name.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LayoutParams;
    use parley::fontique::FontInfoOverride;
    use sepia_core::ChapterDoc;

    fn shape(engine: &mut LayoutEngine, text: &str, typography: TypographyConfig) -> Vec<u64> {
        let doc = ChapterDoc::from_plain_text("test", "Test", text);
        let layout = engine.layout_chapter(
            &doc,
            &LayoutParams {
                viewport_width_px: 800,
                viewport_height_px: 600,
                scale_factor: 1.0,
                typography,
            },
        );
        let mut ids = Vec::new();
        for page in &layout.pages {
            for line in &page.lines {
                for run in line.positioned_runs().iter() {
                    assert!(run.glyphs.iter().all(|glyph| glyph.id != 0), "{text}");
                    ids.push(run.font_data.data.id());
                }
            }
        }
        assert!(!ids.is_empty());
        ids
    }

    #[test]
    fn both_engines_only_load_supplemental_fonts_for_their_scripts() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        for mut engine in [
            LayoutEngine::new_lazy(Some(&dir)),
            LayoutEngine::new(Some(&dir)),
        ] {
            let loaded = |engine: &LayoutEngine, file: &str| {
                engine
                    .loaded_fonts()
                    .iter()
                    .filter(|entry| entry.file_name == file)
                    .count()
            };
            shape(&mut engine, "Reading 中文。", TypographyConfig::default());
            assert_eq!(loaded(&engine, DEVANAGARI_FILE), 0);
            assert_eq!(loaded(&engine, SYMBOLS_FILE), 0);
            let text = format!("{}📚", "Reading ".repeat(64));
            shape(&mut engine, &text, TypographyConfig::default());
            assert_eq!(loaded(&engine, DEVANAGARI_FILE), 0);
            assert_eq!(loaded(&engine, SYMBOLS_FILE), 1);
            shape(&mut engine, "देवनागरी", TypographyConfig::default());
            shape(&mut engine, "पुस्तक 📚", TypographyConfig::default());
            assert_eq!(loaded(&engine, DEVANAGARI_FILE), 1);
            assert_eq!(loaded(&engine, SYMBOLS_FILE), 1);
        }
    }

    #[test]
    fn script_and_emoji_fallbacks_follow_explicit_and_platform_fonts() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        for (file, text) in [(DEVANAGARI_FILE, "पुस्तक"), (SYMBOLS_FILE, "📚")] {
            let mut engine = LayoutEngine::new_lazy(Some(&dir));
            let mut collection = Collection::new(CollectionOptions {
                shared: false,
                system_fonts: false,
            });
            let mut add = |name| {
                let data = font_blob(&dir.join(file)).unwrap();
                let blob_id = data.id();
                let registered = collection.register_fonts(
                    data,
                    Some(FontInfoOverride {
                        family_name: Some(name),
                        ..Default::default()
                    }),
                );
                (registered[0].0, blob_id)
            };
            let (platform, platform_blob) = add("Platform");
            let (_, user_blob) = add("Reader");
            if file == SYMBOLS_FILE {
                collection.set_generic_families(GenericFamily::Emoji, std::iter::once(platform));
            } else {
                collection.set_fallbacks(Script::from_bytes(*b"Deva"), std::iter::once(platform));
            }
            engine.font_cx.collection = collection;
            let mut typography = TypographyConfig::system();
            let ids = shape(&mut engine, text, typography.clone());
            assert!(ids.iter().all(|&id| id == platform_blob));
            typography.fallback_fonts.push("Reader".into());
            let ids = shape(&mut engine, text, typography);
            assert!(ids.iter().all(|&id| id == user_blob));
        }
    }
}
