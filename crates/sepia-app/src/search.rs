//! Search one chapter at a time. Never let a query own a second full-book copy.
use std::ops::Range;
use std::sync::{Arc, Weak};

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use memchr::memmem::Finder;
use sepia_core::{BookId, BookSource, ChapterDoc, SearchSegment};

use crate::scheduler::Shared;

const LIMIT: usize = 5000;
/// Resident byte budget for search results and normalized text buffers (8 MiB).
pub const DEFAULT_SEARCH_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub spine: usize,
    pub block: u32,
    pub bytes: Range<u32>,
}

pub struct Match {
    pub selection: Selection,
    pub excerpt: String,
    pub chapter: Arc<str>,
}

impl Match {
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.excerpt.capacity()
    }
}

fn lower(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// True when no distinct Unicode scalar ever lowercases into any char of `keyword`,
/// allowing SIMD byte matching directly on the original UTF-8 text without folding.
fn is_case_invariant(keyword: &str) -> bool {
    keyword.chars().all(|c| {
        matches!(
            c,
            ' '
                | '0'..='9'
                | '\u{3000}'..='\u{30FF}'
                | '\u{3400}'..='\u{4DBF}'
                | '\u{4E00}'..='\u{9FFF}'
                | '\u{F900}'..='\u{FAFF}'
                | '\u{20000}'..='\u{323AF}'
        )
    })
}

// Most text has a 1:1 byte correspondence. Store exceptions only, mapping
// both halves of a lowercase expansion back to the entire original character.
#[derive(Default)]
struct Folded {
    text: String,
    changes: Vec<SearchSegment>,
}

impl Folded {
    fn normalize(&mut self, block: u32, raw: &str) {
        self.text.clear();
        self.changes.clear();
        if raw.is_ascii() {
            self.text.push_str(raw);
            self.text.make_ascii_lowercase();
            return;
        }
        self.text.reserve(raw.len());
        for (i, c) in raw.char_indices() {
            if c.is_ascii() {
                self.text.push(c.to_ascii_lowercase());
            } else if matches!(
                c,
                '\u{3000}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{323AF}'
            ) {
                self.text.push(c);
            } else {
                let from = self.text.len();
                self.text.extend(c.to_lowercase());
                if self.text.len() - from != c.len_utf8() {
                    self.changes.push(SearchSegment {
                        normalized_range: from as u32..self.text.len() as u32,
                        source_range: i as u32..(i + c.len_utf8()) as u32,
                        block_index: block,
                    });
                }
            }
        }
    }

    fn original(&self, byte: usize, end: bool) -> u32 {
        let byte = byte as u32;
        let n = self
            .changes
            .partition_point(|c| c.normalized_range.start < byte);
        let Some(change) = self.changes[..n].last() else {
            return byte;
        };
        if byte < change.normalized_range.end {
            if end {
                change.source_range.end
            } else {
                change.source_range.start
            }
        } else {
            change.source_range.end + (byte - change.normalized_range.end)
        }
    }
}

fn scan(
    doc: &ChapterDoc,
    spine: usize,
    keyword: &str,
    remaining: usize,
    remaining_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> Vec<Match> {
    let mut hits = Vec::new();
    let mut bytes_used = 0usize;
    let finder = Finder::new(keyword);
    let direct = is_case_invariant(keyword);
    let mut folded = Folded::default();
    let mut tail = String::new();
    let mut previous = None;
    let chapter: Arc<str> = doc.title.chars().take(96).collect::<String>().into();
    for block in &doc.blocks {
        if cancelled() {
            break;
        }
        if previous != Some((block.block_index, block.base_byte_offset)) {
            tail.clear();
        }
        let prefix = tail.len();
        let base = block.base_byte_offset - prefix as u32;
        tail.push_str(&block.text);
        let haystack = if direct {
            tail.as_bytes()
        } else {
            folded.normalize(block.block_index, &tail);
            folded.text.as_bytes()
        };
        for at in finder.find_iter(haystack) {
            let (from, to) = if direct {
                (at as u32, (at + keyword.len()) as u32)
            } else {
                (
                    folded.original(at, false),
                    folded.original(at + keyword.len(), true),
                )
            };
            if to <= prefix as u32 {
                continue;
            }
            let before = &tail[..from as usize];
            let after = &tail[to as usize..];
            let start = before.char_indices().rev().nth(11).map_or(0, |(i, _)| i);
            let end = to as usize + after.char_indices().nth(26).map_or(after.len(), |(i, _)| i);
            let excerpt = tail[start..end].replace(['\n', '\r'], " ");
            let hit = Match {
                selection: Selection {
                    spine,
                    block: block.block_index,
                    bytes: (base + from)..(base + to),
                },
                excerpt,
                chapter: chapter.clone(),
            };
            let hit_bytes = hit.approx_bytes();
            if bytes_used.saturating_add(hit_bytes) > remaining_bytes {
                return hits;
            }
            bytes_used += hit_bytes;
            hits.push(hit);
            if hits.len() >= remaining {
                return hits;
            }
        }
        // A semantic paragraph may span multiple layout chunks. Keep enough
        // source characters for a match crossing the next chunk boundary.
        if let Some((i, _)) = tail.char_indices().rev().nth(keyword.len() + 12) {
            tail.drain(..i);
        }
        previous = Some((
            block.block_index,
            block.base_byte_offset + block.text.len() as u32,
        ));
    }
    hits
}

struct Batch {
    matches: Vec<Match>,
    bytes: usize,
    failed: bool,
    capped: bool,
    last: bool,
}

struct Task {
    shared: Shared,
    id: BookId,
    book: Weak<dyn BookSource>,
    token: Weak<()>,
    keyword: String,
    results: Sender<Batch>,
    waker: Waker,
}

impl Task {
    fn submit(self, spine: usize, remaining: usize, remaining_bytes: usize) {
        self.shared.clone().interactive(move || {
            let cancelled = || self.token.strong_count() == 0;
            if cancelled() {
                return;
            }
            let Some(book) = self.book.upgrade() else {
                return;
            };
            let doc = self.shared.for_search(self.id, book.as_ref(), spine);
            let matches = doc.as_ref().map_or_else(Vec::new, |doc| {
                scan(
                    doc,
                    spine,
                    &self.keyword,
                    remaining,
                    remaining_bytes,
                    cancelled,
                )
            });
            let batch_bytes: usize = matches.iter().map(Match::approx_bytes).sum();
            let left = remaining - matches.len();
            let left_bytes = remaining_bytes.saturating_sub(batch_bytes);
            let budget_full = left_bytes < std::mem::size_of::<Match>() + 64;
            let capped = left == 0 || budget_full;
            let last = capped || spine + 1 >= book.spine().len();
            if cancelled()
                || self
                    .results
                    .send(Batch {
                        matches,
                        bytes: batch_bytes,
                        failed: doc.is_none(),
                        capped,
                        last,
                    })
                    .is_err()
            {
                return;
            }
            self.waker.wake();
            if !last {
                self.submit(spine + 1, left, left_bytes);
            }
        });
    }
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    pub matches: Vec<Match>,
    pub skipped: usize,
    match_bytes: usize,
    capped: bool,
    token: Option<Arc<()>>,
    batches: Option<Receiver<Batch>>,
    pub focus: bool,
}

impl Search {
    pub fn approx_bytes(&self) -> usize {
        self.query.capacity()
            + self.matches.capacity() * std::mem::size_of::<Match>()
            + self
                .match_bytes
                .saturating_sub(self.matches.len() * std::mem::size_of::<Match>())
    }

    pub fn start(&mut self, shared: Shared, id: BookId, book: &Arc<dyn BookSource>, waker: Waker) {
        self.cancel();
        self.matches.clear();
        self.matches.shrink_to_fit();
        self.match_bytes = 0;
        self.capped = false;
        self.skipped = 0;
        let keyword = lower(self.query.trim());
        if keyword.is_empty() || book.spine().is_empty() {
            return;
        }
        let token = Arc::new(());
        let (results, rx) = unbounded();
        self.batches = Some(rx);
        let task = Task {
            shared,
            id,
            book: Arc::downgrade(book),
            token: Arc::downgrade(&token),
            keyword,
            results,
            waker,
        };
        self.token = Some(token);
        let budget = DEFAULT_SEARCH_CACHE_BYTES.saturating_sub(self.query.capacity());
        task.submit(0, LIMIT, budget);
    }

    pub fn cancel(&mut self) {
        self.token = None;
        self.batches = None;
    }

    pub fn poll(&mut self) {
        while let Some(batch) = self.batches.as_ref().and_then(|r| r.try_recv().ok()) {
            self.match_bytes = self.match_bytes.saturating_add(batch.bytes);
            self.matches.extend(batch.matches);
            self.skipped += usize::from(batch.failed);
            self.capped |= batch.capped;
            if batch.last {
                self.cancel();
            }
        }
    }

    pub fn status(&self) -> String {
        let n = self.matches.len();
        if self.batches.is_some() {
            format!("正在搜索 · {n} 处")
        } else if self.capped || n == LIMIT {
            format!("仅显示前 {n} 处")
        } else if self.skipped > 0 {
            format!("{n} 处 · 跳过 {} 章", self.skipped)
        } else if self.query.trim().is_empty() {
            "输入关键词查找全书".into()
        } else {
            format!("找到 {n} 处")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sepia_core::{BlockKind, BlockStyle, InlineSpan, InlineStyle, TextBlock};

    #[test]
    fn expanded_lowercase_and_style_boundaries_map_back_to_source_bytes() {
        let mut block = TextBlock::plain(
            7,
            BlockKind::Paragraph,
            "İ海ABC风K后".into(),
            BlockStyle::default(),
        );
        block.spans.push(InlineSpan::Text {
            byte_range: 5..8,
            style: InlineStyle {
                bold: true,
                ..Default::default()
            },
        });
        let doc = ChapterDoc::new("a", "章", vec![block]);
        for (q, original) in [
            ("i", "İ"),
            ("\u{307}海", "İ海"),
            ("海abc风", "海ABC风"),
            ("k后", "K后"),
            ("后", "后"),
        ] {
            let hits = scan(&doc, 0, q, 5, DEFAULT_SEARCH_CACHE_BYTES, || false);
            assert_eq!(hits.len(), 1);
            let range = &hits[0].selection.bytes;
            assert_eq!(
                &doc.blocks[0].text[range.start as usize..range.end as usize],
                original
            );
        }
    }

    #[test]
    fn split_paragraphs_match_once_and_cancel_before_next_block() {
        let block = TextBlock::plain(
            1,
            BlockKind::Paragraph,
            format!("{}aBc尾", "x".repeat(4095)),
            BlockStyle::default(),
        );
        let doc = ChapterDoc::new("a", "章", vec![block]);
        assert!(doc.blocks.len() > 1);
        let hits = scan(&doc, 0, "abc", 10, DEFAULT_SEARCH_CACHE_BYTES, || false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].selection.bytes, 4095..4098);
        assert!(scan(&doc, 0, "x", 10, DEFAULT_SEARCH_CACHE_BYTES, || true).is_empty());
    }

    #[test]
    fn search_respects_byte_budget_and_reclaims_memory_on_clear() {
        let repeated = "测试关键词出现很多次。".repeat(300);
        let doc = ChapterDoc::from_plain_text("a", "章", &repeated);
        let hits = scan(&doc, 0, "关键词", 5000, 1024, || false);
        let bytes: usize = hits.iter().map(Match::approx_bytes).sum();
        assert!(!hits.is_empty());
        assert!(bytes <= 1024, "expected search scan <= 1024 B, got {bytes}");

        let mut search = Search {
            query: "关键词".into(),
            matches: hits,
            match_bytes: bytes,
            ..Default::default()
        };
        assert!(search.approx_bytes() > 0 && search.approx_bytes() <= DEFAULT_SEARCH_CACHE_BYTES);
        search.query.clear();
        let book: Arc<dyn BookSource> =
            Arc::new(sepia_core::PlainTextBook::single_chapter("书", "a", "x"));
        search.start(
            crate::scheduler::Scheduler::default().shared,
            BookId(1),
            &book,
            Waker::new(|| {}),
        );
        assert!(search.matches.is_empty());
        assert_eq!(search.matches.capacity(), 0);
    }
}
