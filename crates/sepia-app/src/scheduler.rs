//! The render worker owns visible pages (P0) and speculative page rasters
//! (P2). Explicit lookups (P1) can interrupt prefetch. This worker services
//! those lookups before a neighbor (P3) or one chapter of statistics (P4).
pub mod text;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use sepia_core::{BookId, BookSource, ChapterDoc};
use text::TextSession;

/// Sub-budget for parsed `ChapterDoc` entries inside the 16 MiB layout tier.
pub const DOC_CACHE_BYTES: usize = 6 * 1024 * 1024;

struct CachedDoc {
    book: BookId,
    index: usize,
    doc: Arc<ChapterDoc>,
    bytes: usize,
    prefetch: bool,
    active: bool,
    last_used: u64,
}

struct DocCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    entries: Vec<CachedDoc>,
}

impl Default for DocCache {
    fn default() -> Self {
        Self::new(DOC_CACHE_BYTES)
    }
}

impl DocCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            tick: 0,
            entries: Vec::new(),
        }
    }

    fn active_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.active && !e.prefetch)
            .map(|e| e.bytes)
            .sum()
    }

    fn evict_if_needed(&mut self, inserting_prefetch: bool) -> Vec<Arc<ChapterDoc>> {
        let mut evicted = Vec::new();
        while self.cur_bytes > self.max_bytes && !self.entries.is_empty() {
            // Priority under pressure: prefetched neighbor docs first, then non-active docs.
            let pos = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.prefetch)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
                .or_else(|| {
                    self.entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| !e.active)
                        .min_by_key(|(_, e)| e.last_used)
                        .map(|(i, _)| i)
                })
                .or_else(|| {
                    (!inserting_prefetch && self.entries.len() > 1)
                        .then(|| {
                            self.entries
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, e)| e.last_used)
                                .map(|(i, _)| i)
                        })
                        .flatten()
                });
            let Some(i) = pos else {
                break;
            };
            let removed = self.entries.swap_remove(i);
            self.cur_bytes = self.cur_bytes.saturating_sub(removed.bytes);
            evicted.push(removed.doc);
        }
        evicted
    }
}

#[derive(Default)]
struct State {
    docs: Mutex<DocCache>,
    search: Mutex<Weak<TextSession>>,
    interactions: AtomicUsize,
}

impl State {
    fn cached(&self, book: BookId, index: usize) -> Option<Arc<ChapterDoc>> {
        let mut cache = self.docs.lock().unwrap();
        cache.tick += 1;
        let tick = cache.tick;
        let entry = cache
            .entries
            .iter_mut()
            .find(|d| (d.book, d.index) == (book, index))?;
        entry.last_used = tick;
        Some(entry.doc.clone())
    }

    fn cached_active(
        &self,
        book: BookId,
        index: usize,
        keep_existing_active: bool,
    ) -> Option<Arc<ChapterDoc>> {
        let mut cache = self.docs.lock().unwrap();
        let pos = cache
            .entries
            .iter()
            .position(|d| (d.book, d.index) == (book, index))?;
        cache.tick += 1;
        let tick = cache.tick;
        if !keep_existing_active {
            for entry in &mut cache.entries {
                entry.active = false;
            }
        }
        let entry = &mut cache.entries[pos];
        entry.active = true;
        entry.prefetch = false;
        entry.last_used = tick;
        Some(entry.doc.clone())
    }

    // Never hold the cache lock during archive I/O, parsing or destruction.
    fn insert(
        &self,
        book: BookId,
        index: usize,
        doc: Arc<ChapterDoc>,
        prefetch: bool,
        keep_existing_active: bool,
    ) {
        let bytes = doc.approx_bytes();
        let mut cache = self.docs.lock().unwrap();
        if let Some(pos) = cache
            .entries
            .iter()
            .position(|d| (d.book, d.index) == (book, index))
        {
            cache.tick += 1;
            let tick = cache.tick;
            if !prefetch {
                if !keep_existing_active {
                    for entry in &mut cache.entries {
                        entry.active = false;
                    }
                }
                cache.entries[pos].active = true;
                cache.entries[pos].prefetch = false;
            }
            cache.entries[pos].last_used = tick;
            return;
        }
        if prefetch && cache.active_bytes().saturating_add(bytes) > cache.max_bytes {
            return;
        }
        cache.tick += 1;
        let tick = cache.tick;
        if !prefetch && !keep_existing_active {
            for entry in &mut cache.entries {
                entry.active = false;
            }
        }
        cache.entries.push(CachedDoc {
            book,
            index,
            doc,
            bytes,
            prefetch,
            active: !prefetch,
            last_used: tick,
        });
        cache.cur_bytes = cache.cur_bytes.saturating_add(bytes);
        let evicted = cache.evict_if_needed(prefetch);
        drop(cache);
        drop(evicted);
    }

    fn doc_cache_bytes(&self) -> usize {
        self.docs.lock().unwrap().cur_bytes
    }

    fn evict_prefetch(&self) {
        let mut cache = self.docs.lock().unwrap();
        let mut evicted = Vec::new();
        let mut i = 0;
        while i < cache.entries.len() {
            if cache.entries[i].prefetch || !cache.entries[i].active {
                let removed = cache.entries.swap_remove(i);
                cache.cur_bytes = cache.cur_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.doc);
            } else {
                i += 1;
            }
        }
        drop(cache);
        drop(evicted);
    }

    fn clear_other_books(&self, keep: Option<BookId>) {
        let mut cache = self.docs.lock().unwrap();
        let mut evicted = Vec::new();
        let mut i = 0;
        while i < cache.entries.len() {
            if Some(cache.entries[i].book) != keep {
                let removed = cache.entries.swap_remove(i);
                cache.cur_bytes = cache.cur_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.doc);
            } else {
                i += 1;
            }
        }
        drop(cache);
        drop(evicted);
    }
}

#[derive(Clone)]
pub struct Shared {
    state: Arc<State>,
    jobs: Sender<Work>,
}

impl Shared {
    pub fn search_text(&self, id: BookId, book: &Arc<dyn BookSource>) -> Arc<TextSession> {
        let mut slot = self.state.search.lock().unwrap();
        if let Some(text) = slot.upgrade()
            && text.belongs_to(id, book)
        {
            return text;
        }
        let text = Arc::new(TextSession::new(id, book));
        *slot = Arc::downgrade(&text);
        text
    }

    pub fn interactive(&self, job: impl FnOnce() + Send + 'static) {
        self.state.interactions.fetch_add(1, Ordering::AcqRel);
        if self.jobs.send(Work::Interactive(Box::new(job))).is_err() {
            self.state.interactions.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub fn load(
        &self,
        id: BookId,
        book: &dyn BookSource,
        index: usize,
    ) -> Result<Arc<ChapterDoc>, String> {
        self.load_inner(id, book, index, false)
    }

    pub fn load_secondary(
        &self,
        id: BookId,
        book: &dyn BookSource,
        index: usize,
    ) -> Result<Arc<ChapterDoc>, String> {
        self.load_inner(id, book, index, true)
    }

    fn load_inner(
        &self,
        id: BookId,
        book: &dyn BookSource,
        index: usize,
        keep_existing_active: bool,
    ) -> Result<Arc<ChapterDoc>, String> {
        if let Some(doc) = self.state.cached_active(id, index, keep_existing_active) {
            return Ok(doc);
        }
        let doc = Arc::new(book.load_chapter(index).map_err(|e| e.to_string())?);
        self.state
            .insert(id, index, doc.clone(), false, keep_existing_active);
        Ok(doc)
    }

    pub fn doc_cache_bytes(&self) -> usize {
        self.state.doc_cache_bytes()
    }

    pub fn evict_prefetch(&self) {
        self.state.evict_prefetch();
    }

    pub fn clear_other_books(&self, keep: Option<BookId>) {
        self.state.clear_other_books(keep);
    }

    pub fn interaction_pending(&self) -> bool {
        self.state.interactions.load(Ordering::Acquire) != 0
    }

    pub fn finished_prefetch(&self, request: u64) {
        let _ = self.jobs.send(Work::Prefetched(request));
    }
}

pub struct Plan {
    pub id: BookId,
    pub book: Weak<dyn BookSource>,
    pub request: u64,
    pub latest: Weak<AtomicU64>,
    pub neighbor: Option<usize>,
    pub calculate: bool,
    pub waker: Waker,
}

impl Plan {
    fn current(&self) -> bool {
        self.latest
            .upgrade()
            .is_some_and(|v| v.load(Ordering::Acquire) == self.request)
    }
}

enum Work {
    Interactive(Box<dyn FnOnce() + Send>),
    Presented(Plan),
    Prefetched(u64),
}

pub struct Scheduler {
    pub shared: Shared,
    pub calculated: Receiver<(BookId, Vec<u64>)>,
}

impl Default for Scheduler {
    fn default() -> Self {
        let state = Arc::new(State::default());
        let (jobs, rx) = unbounded();
        let (results, calculated) = unbounded();
        let worker = state.clone();
        thread::Builder::new()
            .name("sepia-book-work".into())
            .spawn(move || run(rx, results, worker))
            .expect("spawn book worker");
        Self {
            shared: Shared { state, jobs },
            calculated,
        }
    }
}

impl Scheduler {
    // Submit a bounded unit of user-requested work (e.g. one search chapter,
    // footnote lookup or the thumbnail for an opened drawer).
    pub fn interactive(&self, job: impl FnOnce() + Send + 'static) {
        self.shared.interactive(job);
    }

    pub fn presented(&self, plan: Plan) {
        let _ = self.shared.jobs.send(Work::Presented(plan));
    }
}

struct Scan {
    id: BookId,
    weights: Vec<u64>,
    cursor: usize,
    stopped: bool,
}

impl Scan {
    fn new(id: BookId, len: usize) -> Self {
        Self {
            id,
            weights: vec![0; len],
            cursor: 0,
            stopped: false,
        }
    }

    fn step(
        &mut self,
        plan: &mut Plan,
        state: &State,
        results: &Sender<(BookId, Vec<u64>)>,
    ) -> bool {
        if !plan.current() {
            return false;
        }
        let Some(book) = plan.book.upgrade() else {
            return false;
        };
        if !plan.calculate {
            self.stopped = true;
        }
        let neighbor = plan.neighbor.take();
        if neighbor.is_none() && self.stopped {
            return false;
        }
        let index = neighbor.unwrap_or(self.cursor);
        let search = state
            .search
            .lock()
            .unwrap()
            .upgrade()
            .filter(|text| text.belongs_to(plan.id, &book));
        if neighbor.is_none()
            && let Some(chapter) = search.as_ref().and_then(|s| s.cached(index))
        {
            return self.record(index, chapter.text.chars().count() as u64, plan, results);
        }
        let doc = if let Some(hit) = state.cached(plan.id, index) {
            Some(hit)
        } else {
            book.load_background_chapter(index).ok().map(Arc::new)
        };
        if !plan.current() {
            return false;
        }
        let Some(doc) = doc else {
            // A failed chapter must not turn a partial scan into a calculated percentage.
            self.stopped = true;
            return false;
        };
        if let Some(text) = search {
            text.remember(index, &doc);
        }
        if neighbor.is_some() {
            state.insert(plan.id, index, doc.clone(), true, false);
        }
        if self.stopped {
            return false;
        }
        if self.weights[index] > 0 {
            return true;
        }
        // Count normalized text, not markup or UTF-8 encoding overhead. Keep a
        // non-zero weight for an image-only chapter.
        let mut chars = 0;
        for block in &doc.blocks {
            if !plan.current() {
                return false;
            }
            chars += block.text.chars().count() as u64;
        }
        self.record(index, chars, plan, results)
    }

    fn record(
        &mut self,
        index: usize,
        chars: u64,
        plan: &Plan,
        results: &Sender<(BookId, Vec<u64>)>,
    ) -> bool {
        if !plan.current() {
            return false;
        }
        self.weights[index] = chars.max(1);
        while self.cursor < self.weights.len() && self.weights[self.cursor] != 0 {
            self.cursor += 1;
        }
        if self.cursor == self.weights.len() {
            self.stopped = true;
            if results
                .send((self.id, std::mem::take(&mut self.weights)))
                .is_ok()
            {
                plan.waker.wake();
            }
            return false;
        }
        true
    }
}

fn run(rx: Receiver<Work>, results: Sender<(BookId, Vec<u64>)>, state: Arc<State>) {
    let mut active: Option<Plan> = None;
    let mut scan: Option<Scan> = None;
    // Either the UI or renderer can finish first. Only start speculative
    // work after both have acknowledged this same request.
    let mut prefetched = None;
    loop {
        let work = if let Some(plan) = active.as_mut()
            && prefetched == Some(plan.request)
        {
            match rx.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    if !scan.as_mut().unwrap().step(plan, &state, &results) {
                        active = None;
                    }
                    continue;
                }
            }
        } else {
            match rx.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        match work {
            Work::Interactive(job) => {
                job();
                state.interactions.fetch_sub(1, Ordering::AcqRel);
            }
            Work::Prefetched(request) => prefetched = Some(request),
            Work::Presented(plan) => {
                if !plan.current() {
                    continue;
                }
                if scan.as_ref().is_none_or(|s| s.id != plan.id) {
                    let Some(book) = plan.book.upgrade() else {
                        continue;
                    };
                    if book.spine().is_empty() {
                        continue;
                    }
                    scan = Some(Scan::new(plan.id, book.spine().len()));
                }
                active = Some(plan);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sepia_core::PlainTextBook;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn incomplete_scans_keep_estimates_and_leave_the_next_chapter_readable() {
        use crate::epub;
        use sepia_epub::{EpubBook, ResourceLimits};

        let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
            <manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
            <item id="b" href="b.xhtml" media-type="application/xhtml+xml"/></manifest>
            <spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#;
        let long = format!("<p>{}</p>", "x".repeat(1300));
        let bytes = epub::write_archive(
            std::io::Cursor::new(Vec::new()),
            &[
                ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
                ("OEBPS/content.opf", opf),
                ("OEBPS/a.xhtml", "<p>明月</p>".as_bytes()),
                ("OEBPS/b.xhtml", long.as_bytes()),
            ],
        )
        .unwrap()
        .into_inner();
        let book: Arc<dyn BookSource> = Arc::new(
            EpubBook::from_bytes(
                bytes,
                ResourceLimits {
                    max_total_decompressed_bytes: 3000,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let latest = Arc::new(AtomicU64::new(1));
        let mut plan = Plan {
            id: BookId(1),
            request: 1,
            book: Arc::downgrade(&book),
            latest: Arc::downgrade(&latest),
            calculate: true,
            neighbor: None,
            waker: Waker::new(|| panic!("published partial weights")),
        };
        let mut scan = Scan::new(plan.id, book.spine().len());
        let state = State::default();
        let (tx, rx) = unbounded();
        assert!(scan.step(&mut plan, &state, &tx));
        assert_eq!(scan.weights, [2, 0]);
        latest.store(2, Ordering::Release);
        assert!(!scan.step(&mut plan, &state, &tx));
        assert!(!scan.stopped);
        plan.request = 2;
        assert!(!scan.step(&mut plan, &state, &tx));
        assert!(scan.stopped);
        assert!(rx.is_empty());
        assert!(book.load_chapter(1).is_ok());
    }

    #[test]
    fn lookups_run_while_waiting_for_prefetch_and_stale_plans_do_no_work() {
        let scheduler = Scheduler::default();
        let latest = Arc::new(AtomicU64::new(1));
        let book: Arc<dyn BookSource> =
            Arc::new(PlainTextBook::single_chapter("书", "a", "中文abc"));
        let plan = |request| Plan {
            id: BookId(request),
            request,
            book: Arc::downgrade(&book),
            latest: Arc::downgrade(&latest),
            calculate: true,
            neighbor: Some(0),
            waker: Waker::new(|| {}),
        };
        scheduler.presented(plan(1));
        let (send, started) = unbounded();
        let (finish, wait) = unbounded();
        scheduler.interactive(move || {
            send.send(()).unwrap();
            wait.recv_timeout(TIMEOUT).unwrap();
        });
        started.recv_timeout(TIMEOUT).unwrap();
        assert!(scheduler.shared.interaction_pending());
        assert!(scheduler.shared.state.cached(BookId(1), 0).is_none());
        assert!(scheduler.calculated.is_empty());
        latest.store(2, Ordering::Release);
        scheduler.shared.finished_prefetch(1);
        // Renderer can finish before the UI presents the new page.
        scheduler.shared.finished_prefetch(2);
        scheduler.presented(plan(2));
        finish.send(()).unwrap();
        let result = scheduler.calculated.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(result, (BookId(2), vec![5]));
        assert!(!scheduler.shared.interaction_pending());
        assert!(scheduler.shared.state.cached(BookId(1), 0).is_none());
        assert!(scheduler.shared.state.cached(BookId(2), 0).is_some());
    }

    #[test]
    fn scans_leave_enough_budget_to_read_the_entire_spine() {
        use crate::epub;
        use sepia_epub::{EpubBook, ResourceLimits};
        let manifest = (0..12)
            .map(|i| {
                format!(r#"<item id="id{i}" href="c{i}" media-type="application/xhtml+xml"/>"#)
            })
            .collect::<String>();
        let spine = (0..12)
            .map(|i| format!(r#"<itemref idref="id{i}"/>"#))
            .collect::<String>();
        let opf = format!(
            r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
        );
        let body = format!("<p>{}</p>", "a".repeat(1000));
        let mut files = vec![
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
        ];
        let paths = (0..12).map(|i| format!("OEBPS/c{i}")).collect::<Vec<_>>();
        for p in &paths {
            files.push((p.as_str(), body.as_bytes()));
        }
        let bytes = epub::write_archive(std::io::Cursor::new(Vec::new()), &files)
            .unwrap()
            .into_inner();
        let factory = || {
            Arc::new(
                EpubBook::from_bytes(
                    bytes.clone(),
                    ResourceLimits {
                        max_total_decompressed_bytes: 14_500,
                        ..Default::default()
                    },
                )
                .unwrap(),
            )
        };
        let control = factory();
        for i in 0..12 {
            control.load_chapter(i).unwrap();
        }
        assert!(control.total_decompressed_bytes() < 14_500);
        let book: Arc<dyn BookSource> = factory();
        let scheduler = Scheduler::default();
        let id = BookId(1);
        let latest = Arc::new(AtomicU64::new(1));
        let mut plan = Plan {
            id,
            request: 1,
            book: Arc::downgrade(&book),
            latest: Arc::downgrade(&latest),
            calculate: true,
            neighbor: Some(1),
            waker: Waker::new(|| {}),
        };
        let mut scan = Scan::new(id, 12);
        let (tx, rx) = unbounded();
        scheduler.shared.load(id, book.as_ref(), 0).unwrap();
        while scan.step(&mut plan, &scheduler.shared.state, &tx) {}
        assert!(scan.stopped);
        assert!(rx.is_empty());
        for i in 1..12 {
            scheduler.shared.load(id, book.as_ref(), i).unwrap();
        }
    }

    #[test]
    fn doc_cache_evicts_prefetched_neighbors_before_active_chapter() {
        let state = State::default();
        let big = Arc::new(ChapterDoc::from_plain_text(
            "a",
            "Active",
            &"甲乙丙丁".repeat(400_000),
        ));
        let pref = Arc::new(ChapterDoc::from_plain_text(
            "b",
            "Neighbor",
            &"戊己庚辛".repeat(200_000),
        ));
        let tiny = Arc::new(ChapterDoc::from_plain_text("c", "Tiny", "短章"));
        state.insert(BookId(1), 0, big.clone(), false, false);
        state.insert(BookId(1), 1, pref.clone(), true, false);
        assert!(state.doc_cache_bytes() <= DOC_CACHE_BYTES);
        // Oversized prefetch must not evict the active chapter.
        let giant_prefetch = Arc::new(ChapterDoc::from_plain_text(
            "d",
            "Giant",
            &"壬癸子丑".repeat(600_000),
        ));
        state.insert(BookId(1), 2, giant_prefetch, true, false);
        assert!(state.cached(BookId(1), 0).is_some());
        assert!(state.cached(BookId(1), 2).is_none());
        // Pressure eviction drops prefetched neighbor while preserving active chapter.
        state.insert(BookId(1), 3, tiny, true, false);
        state.evict_prefetch();
        assert!(state.cached(BookId(1), 0).is_some());
        assert!(state.cached(BookId(1), 1).is_none());
        assert!(state.cached(BookId(1), 3).is_none());
    }
}
