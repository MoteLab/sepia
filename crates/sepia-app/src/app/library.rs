//! Reading actions stay ordered within each window. A quick lookup can update
//! the first frame, but writes wait for full identity verification.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use sepia_core::{BookFile, BookId, BookMetadata, BookSource, ReadingAnchor};
use sepia_epub::EpubBook;
use sepia_storage::{Bookmark, ShelfBook, Thumbnail};
use sepia_storage::{Library, LibraryId, Probe, interaction_time};

use super::{BookEntry, SepiaApp};
use crate::frame_log::Action;
use crate::session::ReadingSession;

struct Opening {
    id: BookId,
    probe: Probe,
    meta: BookMetadata,
    chapters: usize,
}

pub(super) enum MarkEdit {
    List,
    Add(ReadingAnchor, String),
    Delete(i64),
}

pub(super) struct ImportOutcome {
    pub books: Vec<ShelfBook>,
    pub imported: usize,
    pub failed: usize,
}

struct ImportBatch {
    paths: VecDeque<PathBuf>,
    imported: usize,
    failed: usize,
    reply: Sender<ImportOutcome>,
}

enum Job {
    Open(Box<Opening>),
    Save(BookId, i64, ReadingAnchor, Option<f32>),
    Weights(BookId, Vec<u64>),
    Shelf(Option<LibraryId>, Sender<Vec<ShelfBook>>),
    Import(ImportBatch),
    Cover(LibraryId, String, Sender<Option<cpui::Bitmap>>),
    Marks(BookId, MarkEdit, Sender<Vec<Bookmark>>),
}

enum Command {
    Queue(Job),
    Retry,
    Flush(Sender<bool>),
}

struct Restored {
    id: BookId,
    anchor: Option<ReadingAnchor>,
    weights: Option<Vec<u64>>,
}

struct Worker {
    library: Library,
    active: Option<(BookId, LibraryId, i64)>,
    results: Sender<Restored>,
    waker: Waker,
}

impl Worker {
    fn publish(&self, data: Restored) {
        if self.results.send(data).is_ok() {
            self.waker.wake();
        }
    }

    fn import_one(&mut self, path: &Path) -> Result<bool, Box<dyn std::error::Error>> {
        let Ok(file) = BookFile::open(path) else {
            return Ok(false);
        };
        let Ok(mut probe) = Probe::from_file(path, file.clone()) else {
            return Ok(false);
        };
        let Ok(epub) = EpubBook::for_shelf(file) else {
            return Ok(false);
        };
        let Ok(file) = probe.verify() else {
            return Ok(false);
        };
        self.library.import(&file, epub.metadata())?;
        Ok(true)
    }

    fn run(&mut self, job: &mut Job) -> Result<(), Box<dyn std::error::Error>> {
        match job {
            Job::Open(open) => {
                let id = open.id;
                let preview = self.library.preview(&open.probe)?;
                if preview.is_some() {
                    self.publish(Restored {
                        id,
                        anchor: preview,
                        weights: None,
                    });
                }
                let file = open.probe.verify()?;
                let key = self.library.register(&file, &open.meta)?;
                let position = self.library.position(key)?;
                self.active = Some((id, key, position.as_ref().map_or(0, |p| p.revision)));
                self.publish(Restored {
                    id,
                    anchor: position.map(|p| p.anchor),
                    weights: self.library.weights(key, open.chapters).unwrap_or_default(),
                });
            }
            Job::Save(id, at, anchor, progress) => {
                if let Some((active, key, revision)) = &mut self.active
                    && active == id
                    && let Some(next) = self
                        .library
                        .save_with_progress(*key, *revision, *at, anchor, *progress)?
                {
                    *revision = next;
                }
            }
            Job::Shelf(remove, reply) => {
                if let Some(id) = *remove {
                    self.library.remove_from_shelf(id)?;
                }
                let _ = reply.send(self.library.shelf()?);
                self.waker.wake();
            }
            Job::Import(batch) => {
                if let Some(path) = batch.paths.front() {
                    if self.import_one(path)? {
                        batch.imported += 1;
                    } else {
                        batch.failed += 1;
                    }
                    batch.paths.pop_front();
                }
                if batch.paths.is_empty() {
                    let _ = batch.reply.send(ImportOutcome {
                        books: self.library.shelf()?,
                        imported: batch.imported,
                        failed: batch.failed,
                    });
                    self.waker.wake();
                }
            }
            Job::Cover(id, path, reply) => {
                let cover = self.library.thumbnail(*id).ok().flatten().or_else(|| {
                    let file = BookFile::open(&*path).ok()?;
                    let mut probe = Probe::from_file(Path::new(path), file.clone()).ok()?;
                    let book = EpubBook::for_shelf(file).ok()?;
                    let (width, height, rgba) =
                        crate::worker::decode_cover_thumbnail(&book, 180, 256)?;
                    let thumb = Thumbnail {
                        width,
                        height,
                        rgba: rgba.to_vec(),
                    };
                    let verified = probe.verify().ok()?;
                    if !self.library.cache_thumbnail(*id, &verified, &thumb).ok()? {
                        return None;
                    }
                    Some(thumb)
                });
                let _ = reply
                    .send(cover.and_then(|c| cpui::Bitmap::from_rgba(c.width, c.height, c.rgba)));
                self.waker.wake();
            }
            Job::Marks(id, edit, reply) => {
                if let Some((active, key, _)) = self.active
                    && *id == active
                {
                    match edit {
                        MarkEdit::List => {}
                        MarkEdit::Add(anchor, chapter) => {
                            let excerpt = anchor.context.as_deref().unwrap_or("插图");
                            self.library.bookmark(key, anchor, chapter, excerpt)?;
                        }
                        MarkEdit::Delete(mark) => self.library.delete_bookmark(key, *mark)?,
                    }
                    let _ = reply.send(self.library.bookmarks(key)?);
                    self.waker.wake();
                }
            }
            Job::Weights(id, weights) => {
                if let Some((active, key, _)) = self.active
                    && active == *id
                {
                    // Recomputable data must never prevent saving the next turn.
                    let _ = self.library.save_weights(key, weights);
                }
            }
        }
        Ok(())
    }
}

fn enqueue(pending: &mut VecDeque<Job>, job: Job) {
    // Reading actions can pass a batch between files. Shelf updates must stay
    // in the order their receivers expect.
    let index = match job {
        Job::Open(_) | Job::Save(..) | Job::Weights(..) | Job::Marks(..) => pending
            .iter()
            .position(|j| matches!(j, Job::Import(_)))
            .unwrap_or(pending.len()),
        Job::Import(_) | Job::Shelf(..) | Job::Cover(..) => pending.len(),
    };
    if index > 0
        && let (Job::Save(old, ..), Job::Save(new, ..)) = (&pending[index - 1], &job)
        && old == new
    {
        pending[index - 1] = job;
    } else {
        pending.insert(index, job);
    }
}

fn serve(
    directory: PathBuf,
    commands: Receiver<Command>,
    results: Sender<Restored>,
    failed: Arc<AtomicBool>,
    waker: Waker,
) {
    let mut worker = None;
    let mut pending = VecDeque::new();
    while let Ok(command) = commands.recv() {
        let flush = match command {
            Command::Queue(job) => {
                enqueue(&mut pending, job);
                if failed.load(Ordering::Acquire) {
                    continue;
                }
                None
            }
            Command::Retry => None,
            Command::Flush(reply) => Some(reply),
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            while let Some(job) = pending.front_mut() {
                // A flush is a barrier: finish all earlier files before replying.
                if matches!(job, Job::Import(_)) && flush.is_none() && !commands.is_empty() {
                    break;
                }
                if worker.is_none() {
                    worker = Some(Worker {
                        library: Library::open(&directory)?,
                        active: None,
                        results: results.clone(),
                        waker: waker.clone(),
                    });
                }
                worker.as_mut().unwrap().run(job)?;
                if !matches!(job, Job::Import(batch) if !batch.paths.is_empty()) {
                    pending.pop_front();
                }
            }
            Ok(())
        })();
        if let Err(e) = &result {
            eprintln!("书库读写失败：{e}");
        }
        if failed.swap(result.is_err(), Ordering::AcqRel) != result.is_err() {
            waker.wake();
        }
        if let Some(reply) = flush {
            let _ = reply.send(result.is_ok());
        }
    }
}

pub(super) struct Client {
    commands: Sender<Command>,
    results: Receiver<Restored>,
    failed: Arc<AtomicBool>,
    navigated: bool,
    input: Option<i64>,
    preview: Option<ReadingAnchor>,
}

impl Client {
    pub fn start(directory: PathBuf, waker: Waker) -> Self {
        let (commands, rx) = unbounded();
        let (tx, results) = unbounded();
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        std::thread::Builder::new()
            .name("sepia-library".into())
            .spawn(move || serve(directory, rx, tx, flag, waker))
            .expect("spawn library worker");
        Self {
            commands,
            results,
            failed,
            navigated: false,
            input: None,
            preview: None,
        }
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn retry(&self) {
        self.send(Command::Retry);
    }

    pub fn flush(&self) -> bool {
        let (reply, rx) = bounded(1);
        self.send(Command::Flush(reply));
        rx.recv().unwrap_or(false)
    }

    pub fn shelf(&self, remove: Option<LibraryId>) -> Receiver<Vec<ShelfBook>> {
        let (send, rx) = bounded(1);
        self.send(Command::Queue(Job::Shelf(remove, send)));
        rx
    }

    pub fn import(&self, paths: Vec<PathBuf>) -> Receiver<ImportOutcome> {
        let (send, rx) = bounded(1);
        self.send(Command::Queue(Job::Import(ImportBatch {
            paths: paths.into(),
            imported: 0,
            failed: 0,
            reply: send,
        })));
        rx
    }

    pub fn cover(&self, book: &ShelfBook) -> Receiver<Option<cpui::Bitmap>> {
        let (send, rx) = bounded(1);
        self.send(Command::Queue(Job::Cover(book.id, book.path.clone(), send)));
        rx
    }

    pub fn marks(&self, id: BookId, edit: MarkEdit) -> Receiver<Vec<Bookmark>> {
        let (send, rx) = bounded(1);
        self.send(Command::Queue(Job::Marks(id, edit, send)));
        rx
    }

    pub fn navigation(&mut self) {
        self.navigated = true;
        self.input = Some(interaction_time());
    }

    /// Returns whether navigation queued a new reading position.
    pub fn adopted(&mut self, entry: &BookEntry, session: &ReadingSession) -> bool {
        // Opening, repainting, resizing and closing are not reading actions.
        let Some(at) = self.input.take() else {
            return false;
        };
        let progress = session
            .last_pagination()
            .map(|page| entry.progress(page.spine_index, page.chapter_fraction()) / 100.0);
        self.send(Command::Queue(Job::Save(
            entry.id,
            at,
            session.current_anchor.clone(),
            progress,
        )));
        true
    }

    pub fn cache(&self, id: BookId, weights: &[u64]) {
        self.send(Command::Queue(Job::Weights(id, weights.to_vec())));
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.flush();
    }
}

impl SepiaApp {
    pub(super) fn open_library_entry(&mut self) {
        let Some(client) = &mut self.library else {
            return;
        };
        client.navigated = false;
        client.input = None;
        client.preview = None;
        let entry = &self.books[self.active_book_idx];
        if let Some(path) = &entry.book_key {
            match Probe::open(path.as_ref()) {
                Ok(probe) => {
                    self.restore_failed = false;
                    client.send(Command::Queue(Job::Open(Box::new(Opening {
                        id: entry.id,
                        probe,
                        meta: entry.book.metadata().clone(),
                        chapters: entry.book.spine().len(),
                    }))));
                }
                Err(_) => self.restore_failed = true,
            }
        }
    }

    pub(crate) fn poll_library(&mut self) {
        let Some(client) = &mut self.library else {
            return;
        };
        let entry = &mut self.books[self.active_book_idx];
        let Some(result) = client
            .results
            .try_iter()
            .filter(|r| r.id == entry.id)
            .last()
        else {
            return;
        };
        if let Some(weights) = result.weights {
            entry.calibrate(weights);
        }
        if client.navigated || client.preview == result.anchor {
            return;
        }
        client.preview = result.anchor.clone();
        if let Some(anchor) = result.anchor
            && let Some(index) = entry.book.spine_index_for_href(&anchor.spine_href)
        {
            self.session.restore(index, anchor);
        } else {
            // Identical edges but different interiors: abandon the provisional page.
            self.session.open(entry.book.as_ref());
        }
        self.schedule(Action::Open);
    }
}
