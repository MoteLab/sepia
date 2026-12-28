//! Text shared by in-book search and progress calibration. A search panel
//! owns the session. The worker never keeps a book or a closed panel alive.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use sepia_core::{BookId, BookSource, ChapterDoc};

use super::Shared;

// Reserve most of the 8 MiB tier for the actual 5,000 results. Keep the
// prefix that fits rather than evicting the start on a long sequential scan.
pub const TEXT_BUDGET: usize = 2304 * 1024;

fn short_title(title: &str) -> &str {
    let end = title
        .char_indices()
        .nth(96)
        .map_or(title.len(), |(at, _)| at);
    &title[..end]
}

pub struct TextSession {
    id: BookId,
    book: Weak<dyn BookSource>,
    bytes: AtomicUsize,
    chapters: Box<[OnceLock<Box<Chapter>>]>,
}

impl TextSession {
    pub(super) fn new(id: BookId, book: &Arc<dyn BookSource>) -> Self {
        let overhead = size_of::<Self>() + 2 * size_of::<usize>();
        let slots = book
            .spine()
            .len()
            .min((TEXT_BUDGET - overhead) / size_of::<OnceLock<Box<Chapter>>>());
        let chapters = std::iter::repeat_with(OnceLock::new)
            .take(slots)
            .collect::<Box<[_]>>();
        Self {
            id,
            book: Arc::downgrade(book),
            bytes: AtomicUsize::new(overhead + size_of_val(&*chapters)),
            chapters,
        }
    }

    pub(super) fn belongs_to(&self, id: BookId, book: &Arc<dyn BookSource>) -> bool {
        self.id == id && self.book.ptr_eq(&Arc::downgrade(book))
    }

    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    pub fn book(&self) -> Option<Arc<dyn BookSource>> {
        self.book.upgrade()
    }

    pub(super) fn cached(&self, index: usize) -> Option<&Chapter> {
        self.chapters.get(index)?.get().map(Box::as_ref)
    }

    // Search and calibration run on the same serial worker. Only the byte
    // counter is also read by the UI, so no lock spans parsing or matching.
    pub(super) fn remember(&self, index: usize, doc: &ChapterDoc) {
        let Some(slot) = self.chapters.get(index) else {
            return;
        };
        if slot.get().is_some() {
            return;
        }
        let len = doc.total_text_bytes();
        let title = short_title(&doc.title);
        let bytes = size_of::<Chapter>() + title.len() + doc.blocks.len() * size_of::<Span>() + len;
        if self.bytes() + bytes > TEXT_BUDGET {
            return;
        }
        let mut text = String::with_capacity(len);
        let spans = doc
            .blocks
            .iter()
            .map(|b| {
                let start = text.len() as u32;
                text.push_str(&b.text);
                Span {
                    block: b.block_index,
                    offset: b.base_byte_offset,
                    start,
                    end: text.len() as u32,
                }
            })
            .collect();
        let chapter = Chapter {
            title: title.into(),
            text: text.into_boxed_str(),
            spans,
        };
        if slot.set(Box::new(chapter)).is_ok() {
            self.bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub fn load<'a>(
        &'a self,
        shared: &Shared,
        book: &dyn BookSource,
        index: usize,
    ) -> Option<Source<'a>> {
        if let Some(text) = self.cached(index) {
            return Some(Source::Cached(text));
        }
        let doc = shared
            .state
            .cached(self.id, index)
            .or_else(|| book.load_background_chapter(index).ok().map(Arc::new))?;
        self.remember(index, &doc);
        Some(match self.cached(index) {
            Some(chapter) => Source::Cached(chapter),
            None => Source::Parsed(doc),
        })
    }
}

pub struct Chapter {
    title: Box<str>,
    pub(super) text: Box<str>,
    spans: Box<[Span]>,
}

struct Span {
    block: u32,
    offset: u32,
    start: u32,
    end: u32,
}

pub enum Source<'a> {
    Cached(&'a Chapter),
    Parsed(Arc<ChapterDoc>),
}

pub struct Fragment<'a> {
    pub block_index: u32,
    pub base_byte_offset: u32,
    pub text: &'a str,
}

impl Source<'_> {
    pub fn contiguous_text(&self) -> Option<&str> {
        match self {
            Self::Cached(c) => Some(&c.text),
            Self::Parsed(_) => None,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Cached(c) => &c.title,
            Self::Parsed(doc) => short_title(&doc.title),
        }
    }

    pub fn blocks(&self) -> impl Iterator<Item = Fragment<'_>> {
        let len = match self {
            Self::Cached(c) => c.spans.len(),
            Self::Parsed(doc) => doc.blocks.len(),
        };
        (0..len).map(|i| match self {
            Self::Cached(c) => {
                let span = &c.spans[i];
                Fragment {
                    block_index: span.block,
                    base_byte_offset: span.offset,
                    text: &c.text[span.start as usize..span.end as usize],
                }
            }
            Self::Parsed(doc) => {
                let block = &doc.blocks[i];
                Fragment {
                    block_index: block.block_index,
                    base_byte_offset: block.base_byte_offset,
                    text: &block.text,
                }
            }
        })
    }
}
