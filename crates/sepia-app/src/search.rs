//! Search one chapter at a time. Never let a query own a second full-book copy.
use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use cpui::Waker;
use memchr::memmem::Finder;
use sepia_core::{BookId, BookSource, SearchSegment};

use crate::scheduler::Shared;
use crate::scheduler::text::{Source, TEXT_BUDGET, TextSession};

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
    pub excerpt: Box<str>,
    /// The excerpt includes at most 12 Unicode scalars before the match.
    context_bytes: u8,
    pub chapter: Arc<str>,
}

impl Match {
    pub fn excerpt_parts(&self) -> (&str, &str, &str) {
        let (before, tail) = self.excerpt.split_at(usize::from(self.context_bytes));
        let (hit, after) = tail.split_at(self.selection.bytes.len());
        (before, hit, after)
    }

    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.excerpt.len()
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
    fn normalize(&mut self, block: u32, raw: &str, ascii_needle: bool) {
        self.text.clear();
        self.changes.clear();
        if raw.is_ascii() || (ascii_needle && !raw.contains('İ') && !raw.contains('K')) {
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

    // Only called at a source character boundary, so a lowercase expansion
    // is always completely before or after this cut.
    fn normalized(&self, byte: usize) -> usize {
        let n = self
            .changes
            .partition_point(|c| c.source_range.end as usize <= byte);
        self.changes[..n].last().map_or(byte, |change| {
            change.normalized_range.end as usize + byte - change.source_range.end as usize
        })
    }
}

struct Query {
    finder: Finder<'static>,
    direct: bool,
    ascii_needle: bool,
    ascii_probe: Option<u8>,
    remaining: usize,
    budget: usize,
}

impl Query {
    fn new(keyword: &str, remaining: usize, budget: usize) -> Self {
        // A required ASCII letter is a cheap negative test for multilingual
        // text. İ and K can lowercase to ASCII, so never probe with i or k.
        let ascii_probe = keyword
            .bytes()
            .find(|b| b.is_ascii_lowercase() && !matches!(b, b'i' | b'k'));
        Self {
            finder: Finder::new(keyword).into_owned(),
            direct: is_case_invariant(keyword),
            ascii_needle: keyword.is_ascii(),
            ascii_probe,
            remaining,
            budget,
        }
    }

    fn scan(&mut self, doc: &Source<'_>, spine: usize, cancelled: impl Fn() -> bool) -> Batch {
        let mut batch = Batch::default();
        if let Some(letter) = self.ascii_probe
            && let Some(text) = doc.contiguous_text()
            && memchr::memchr2(letter, letter.to_ascii_uppercase(), text.as_bytes()).is_none()
        {
            return batch;
        }
        let keyword = self.finder.needle();
        let mut folded = Folded::default();
        let mut tail = String::new();
        let mut resume = 0;
        let mut chapter: Option<Arc<str>> = None;
        let mut blocks = doc.blocks().peekable();
        while let Some(block) = blocks.next() {
            if cancelled() {
                break;
            }
            let continues = blocks.peek().is_some_and(|next| {
                next.block_index == block.block_index
                    && next.base_byte_offset == block.base_byte_offset + block.text.len() as u32
            });
            if tail.is_empty()
                && !continues
                && let Some(letter) = self.ascii_probe
                && memchr::memchr2(letter, letter.to_ascii_uppercase(), block.text.as_bytes())
                    .is_none()
            {
                continue;
            }
            let base = block.base_byte_offset - tail.len() as u32;
            let text = if tail.is_empty() {
                block.text
            } else {
                tail.push_str(block.text);
                &tail
            };
            let haystack = if self.direct {
                text.as_bytes()
            } else {
                // A retained suffix must have the same normalized length
                // on both passes, even if its preceding characters changed.
                let local_needle = self.ascii_needle && !continues && tail.is_empty();
                folded.normalize(block.block_index, text, local_needle);
                folded.text.as_bytes()
            };
            let mut next = resume.max(haystack.len().saturating_sub(keyword.len() - 1));
            for relative in self.finder.find_iter(&haystack[resume..]) {
                let at = resume + relative;
                next = next.max(at + keyword.len());
                let (from, to) = if self.direct {
                    (at as u32, (at + keyword.len()) as u32)
                } else {
                    (
                        folded.original(at, false),
                        folded.original(at + keyword.len(), true),
                    )
                };
                let before = &text[..from as usize];
                let after = &text[to as usize..];
                let start = before.char_indices().rev().nth(11).map_or(0, |(i, _)| i);
                let end =
                    to as usize + after.char_indices().nth(26).map_or(after.len(), |(i, _)| i);
                let excerpt = text[start..end].replace(['\n', '\r'], " ");
                let first = chapter.is_none();
                let title = chapter.get_or_insert_with(|| Arc::from(doc.title()));
                let hit = Match {
                    selection: Selection {
                        spine,
                        block: block.block_index,
                        bytes: (base + from)..(base + to),
                    },
                    excerpt: excerpt.into_boxed_str(),
                    context_bytes: (from as usize - start) as u8,
                    chapter: title.clone(),
                };
                let mut bytes = hit.approx_bytes();
                if first {
                    bytes += title.len() + 2 * size_of::<usize>();
                }
                // Reserve for growth of the result vector as batches are merged.
                let charge = bytes + size_of::<Match>();
                if charge > self.budget {
                    batch.capped = true;
                    return batch;
                }
                self.budget -= charge;
                self.remaining -= 1;
                batch.bytes += bytes;
                batch.matches.push(hit);
                if self.remaining == 0 {
                    batch.capped = true;
                    return batch;
                }
            }
            if continues {
                // Keep context for excerpts, but resume *after* the previous
                // non-overlapping match, in normalized bytes even inside İ.
                let cut = text
                    .char_indices()
                    .rev()
                    .nth(keyword.len() + 12)
                    .map_or(0, |(i, _)| i);
                resume = next
                    - if self.direct {
                        cut
                    } else {
                        folded.normalized(cut)
                    };
                if tail.is_empty() {
                    tail.push_str(&block.text[cut..]);
                } else {
                    tail.drain(..cut);
                }
            } else {
                tail.clear();
                resume = 0;
            }
        }
        batch
    }
}

#[derive(Default)]
struct Batch {
    matches: Vec<Match>,
    bytes: usize,
    skipped: usize,
    capped: bool,
    last: bool,
    notified: bool,
}

impl Batch {
    fn changed(&self) -> bool {
        self.last || self.skipped > 0 || !self.matches.is_empty()
    }
}

struct Task {
    shared: Shared,
    text: Weak<TextSession>,
    query: Query,
    results: Weak<Mutex<Batch>>,
    waker: Waker,
    last_wake: Option<Instant>,
}

impl Task {
    fn submit(mut self, spine: usize) {
        self.shared.clone().interactive(move || {
            let cancelled = || self.results.strong_count() == 0;
            if cancelled() {
                return;
            }
            let Some(text) = self.text.upgrade() else {
                return;
            };
            let Some(book) = text.book() else {
                return;
            };
            let mut batch = match text.load(&self.shared, book.as_ref(), spine) {
                Some(doc) => self.query.scan(&doc, spine, cancelled),
                None => Batch {
                    skipped: 1,
                    ..Default::default()
                },
            };
            let last = batch.capped || spine + 1 >= book.spine().len();
            batch.last = last;
            if batch.changed() {
                let Some(results) = self.results.upgrade() else {
                    return;
                };
                // Publish one wake per unconsumed batch. Never hold the lock
                // during I/O, matching, or a callback to the event loop.
                let mut pending = results.lock().unwrap();
                if !pending.changed() {
                    *pending = batch;
                } else {
                    pending.matches.append(&mut batch.matches);
                    pending.bytes += batch.bytes;
                    pending.skipped += batch.skipped;
                    pending.capped = batch.capped;
                    pending.last = last;
                }
                // Show the first match and completion immediately. While the
                // user is typing, do not wake once for every tiny chapter.
                let wake = !pending.notified
                    && (last
                        || self
                            .last_wake
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(8)));
                if wake {
                    pending.notified = true;
                    self.last_wake = Some(Instant::now());
                }
                drop(pending);
                if wake {
                    self.waker.wake();
                }
            }
            if !last && !cancelled() {
                self.submit(spine + 1);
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
    text: Option<Arc<TextSession>>,
    batches: Option<Arc<Mutex<Batch>>>,
    pub focus: bool,
}

impl Search {
    pub fn approx_bytes(&self) -> usize {
        let queued = self.batches.as_ref().map_or(0, |b| {
            let batch = b.lock().unwrap();
            batch.bytes + (batch.matches.capacity() - batch.matches.len()) * size_of::<Match>()
        });
        self.query.capacity()
            + self.text.as_ref().map_or(0, |t| t.bytes())
            + queued
            + (self.matches.capacity() - self.matches.len()) * size_of::<Match>()
            + self.match_bytes
    }

    pub fn start(&mut self, shared: Shared, id: BookId, book: &Arc<dyn BookSource>, waker: Waker) {
        self.batches = None;
        self.matches = Vec::new();
        self.match_bytes = 0;
        self.capped = false;
        self.skipped = 0;
        let keyword = lower(self.query.trim());
        if keyword.is_empty() || book.spine().is_empty() {
            return;
        }
        let text = shared.search_text(id, book);
        let results = Arc::new(Mutex::new(Batch::default()));
        let budget = DEFAULT_SEARCH_CACHE_BYTES
            .saturating_sub(TEXT_BUDGET + self.query.capacity() + keyword.len());
        let task = Task {
            shared,
            text: Arc::downgrade(&text),
            query: Query::new(&keyword, LIMIT, budget),
            results: Arc::downgrade(&results),
            waker,
            last_wake: None,
        };
        self.text = Some(text);
        self.batches = Some(results);
        task.submit(0);
    }

    pub fn poll(&mut self) {
        let Some(results) = &self.batches else {
            return;
        };
        let batch = std::mem::take(&mut *results.lock().unwrap());
        self.match_bytes += batch.bytes;
        if self.matches.is_empty() {
            self.matches = batch.matches;
        } else {
            self.matches.extend(batch.matches);
        }
        self.skipped += batch.skipped;
        self.capped |= batch.capped;
        if batch.last {
            self.batches = None;
        }
    }

    pub fn cancel(&mut self) {
        self.batches = None;
        self.text = None;
        self.focus = false;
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
mod tests;
