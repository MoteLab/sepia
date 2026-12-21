use std::sync::{Arc, Mutex};

use hashlink::LinkedHashMap;

use crate::css::StyleSheet;

/// Per-book budget for parsed external CSS, independent of chapter eviction.
const CSS_CACHE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Entries {
    sheets: LinkedHashMap<String, (Arc<StyleSheet>, usize)>,
    bytes: usize,
}

pub(crate) struct StylesheetCache {
    entries: Mutex<Entries>,
    budget: usize,
}

impl Default for StylesheetCache {
    fn default() -> Self {
        Self::new(CSS_CACHE_BYTES)
    }
}

impl StylesheetCache {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            entries: Mutex::default(),
            budget,
        }
    }

    pub(crate) fn get(&self, path: &str) -> Option<Arc<StyleSheet>> {
        let mut entries = self.entries.lock().ok()?;
        let (sheet, _) = entries.sheets.to_back(path)?;
        Some(Arc::clone(sheet))
    }

    pub(crate) fn insert(&self, path: String, sheet: Arc<StyleSheet>) -> Arc<StyleSheet> {
        // Walk the parsed selectors outside the lock. A large one-off stylesheet
        // can still style this chapter without displacing reusable entries.
        let bytes =
            sheet.approx_bytes() + path.capacity() + size_of::<(String, Arc<StyleSheet>, usize)>();
        if bytes > self.budget {
            return sheet;
        }
        let Ok(mut entries) = self.entries.lock() else {
            return sheet;
        };
        // A concurrent background parse may have filled this miss.
        if let Some((existing, _)) = entries.sheets.to_back(&path) {
            return Arc::clone(existing);
        }
        while entries.bytes > self.budget - bytes {
            let (_, (_, evicted)) = entries.sheets.pop_front().expect("nonempty CSS cache");
            entries.bytes -= evicted;
        }
        entries.sheets.insert(path, (Arc::clone(&sheet), bytes));
        entries.bytes += bytes;
        sheet
    }
}
