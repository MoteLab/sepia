//! Search one chapter at a time. Never let a query own a second full-book copy.
use std::ops::Range;
use std::sync::{Arc, Weak};

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use memchr::memmem::Finder;
use sepia_core::{BookId, BookSource, ChapterDoc, SearchSegment};

use crate::scheduler::Shared;

const LIMIT: usize = 5000;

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

fn lower(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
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
        for (i, c) in raw.char_indices() {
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
    cancelled: impl Fn() -> bool,
) -> Vec<Match> {
    let mut hits = Vec::new();
    let finder = Finder::new(keyword);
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
        folded.normalize(block.block_index, &tail);
        for at in finder.find_iter(folded.text.as_bytes()) {
            let from = folded.original(at, false);
            let to = folded.original(at + keyword.len(), true);
            if to <= prefix as u32 {
                continue;
            }
            let before = &tail[..from as usize];
            let after = &tail[to as usize..];
            let start = before.char_indices().rev().nth(11).map_or(0, |(i, _)| i);
            let end = to as usize + after.char_indices().nth(26).map_or(after.len(), |(i, _)| i);
            let excerpt = tail[start..end].replace(['\n', '\r'], " ");
            hits.push(Match {
                selection: Selection {
                    spine,
                    block: block.block_index,
                    bytes: (base + from)..(base + to),
                },
                excerpt,
                chapter: chapter.clone(),
            });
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
    failed: bool,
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
    fn submit(self, spine: usize, remaining: usize) {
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
                scan(doc, spine, &self.keyword, remaining, cancelled)
            });
            let left = remaining - matches.len();
            let last = left == 0 || spine + 1 >= book.spine().len();
            if cancelled()
                || self
                    .results
                    .send(Batch {
                        matches,
                        failed: doc.is_none(),
                        last,
                    })
                    .is_err()
            {
                return;
            }
            self.waker.wake();
            if !last {
                self.submit(spine + 1, left);
            }
        });
    }
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    pub matches: Vec<Match>,
    pub skipped: usize,
    token: Option<Arc<()>>,
    batches: Option<Receiver<Batch>>,
    pub focus: bool,
}

impl Search {
    pub fn start(&mut self, shared: Shared, id: BookId, book: &Arc<dyn BookSource>, waker: Waker) {
        self.cancel();
        self.matches.clear();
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
        task.submit(0, LIMIT);
    }

    pub fn cancel(&mut self) {
        self.token = None;
        self.batches = None;
    }

    pub fn poll(&mut self) {
        while let Some(batch) = self.batches.as_ref().and_then(|r| r.try_recv().ok()) {
            self.matches.extend(batch.matches);
            self.skipped += usize::from(batch.failed);
            if batch.last {
                self.cancel();
            }
        }
    }

    pub fn status(&self) -> String {
        let n = self.matches.len();
        if self.batches.is_some() {
            format!("正在搜索 · {n} 处")
        } else if n == LIMIT {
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
            let hits = scan(&doc, 0, q, 5, || false);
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
        let hits = scan(&doc, 0, "abc", 10, || false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].selection.bytes, 4095..4098);
        assert!(scan(&doc, 0, "x", 10, || true).is_empty());
    }
}
