//! Keep the original file and its fingerprint together from parsing through
//! registration. Only the latest requested book can replace the current view.
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use cpui::Waker;
use crossbeam_channel::{Receiver, TryRecvError, bounded};
use sepia_core::{BookFile, BookId, BookSource};
use sepia_epub::EpubBook;
use sepia_storage::Probe;

use super::{BookEntry, SepiaApp};

impl BookEntry {
    pub(super) fn from_epub(id: BookId, path: &Path) -> Result<Self, String> {
        let file = BookFile::open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "文件已移动或不存在".to_owned(),
            std::io::ErrorKind::PermissionDenied => "没有读取此文件的权限".to_owned(),
            _ => e.to_string(),
        })?;
        let probe = Probe::from_file(path, file.clone()).map_err(|e| e.to_string())?;
        let book = EpubBook::from_file(file).map_err(|e| e.to_string())?;
        let mut entry = Self::from_source(
            id,
            book.metadata().title.clone(),
            Some(probe.path().to_owned()),
            Arc::new(book),
        );
        entry.probe = Some(probe);
        Ok(entry)
    }
}

pub(super) struct PendingOpen {
    path: PathBuf,
    result: Receiver<Result<BookEntry, String>>,
    // A command-line open starts before the native event loop has a waker.
    waker: Arc<OnceLock<Waker>>,
}

impl SepiaApp {
    pub(crate) fn open_epub_file(&mut self, path: &Path) {
        let id = BookId(self.next_book_id);
        self.next_book_id += 1;
        let (send, result) = bounded(1);
        let waker = Arc::new(OnceLock::<Waker>::new());
        if let Some(ready) = &self.waker {
            let _ = waker.set(ready.clone());
        }
        let pending = Arc::downgrade(&waker);
        self.failed_path = None;
        self.opening = Some(PendingOpen {
            path: path.to_owned(),
            result,
            waker,
        });
        if !self.has_book() {
            self.status_error = None;
        }
        let path = path.to_owned();
        self.scheduler.interactive(move || {
            if pending.strong_count() == 0 {
                return;
            }
            let entry = BookEntry::from_epub(id, &path);
            if send.send(entry).is_ok()
                && let Some(ready) = pending.upgrade()
                && let Some(waker) = ready.get()
            {
                waker.wake();
            }
        });
    }

    pub(super) fn poll_open(&mut self, waker: Waker) -> bool {
        let Some(opening) = &self.opening else {
            return false;
        };
        let _ = opening.waker.set(waker);
        // The previous book's Save must enter the library queue before Open.
        if self.navigation_in_flight() {
            return false;
        }
        let result = match opening.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("读取任务中断".into()),
        };
        let opening = self.opening.take().unwrap();
        match result {
            Ok(entry) => {
                if let Some(shelf) = self.shelf.take() {
                    self.shelf_cache = shelf.into_cache();
                }
                self.books = vec![entry];
                self.active_book_idx = 0;
                self.is_sample_mode = false;
                self.activate_book();
            }
            Err(error) => {
                if self.shelf.is_some() || self.page_bitmap.is_some() {
                    self.notice = Some("无法打开这本书，请检查文件位置或格式");
                } else {
                    self.failed_path = Some(opening.path);
                    self.clear_page(Some(error));
                }
            }
        }
        true
    }
}
