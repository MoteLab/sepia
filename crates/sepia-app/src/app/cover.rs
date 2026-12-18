//! A separate queue keeps optional thumbnail work out of the page renderer.
use std::sync::{Arc, Weak};
use std::thread;

use cpui::{Bitmap, Waker};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use sepia_core::BookSource;

use crate::worker::decode_cover_thumbnail;

struct Job {
    book: Weak<dyn BookSource>,
    reply: Sender<Option<Bitmap>>,
    waker: Waker,
}

#[derive(Default)]
enum Cover {
    #[default]
    Idle,
    Loading(Receiver<Option<Bitmap>>),
    Finished(Option<Bitmap>),
}

#[derive(Default)]
pub(super) struct CoverLoader {
    jobs: Option<Sender<Job>>,
    cover: Cover,
}

impl CoverLoader {
    pub fn reset(&mut self) {
        // Dropping this book's receiver also discards any late reply.
        self.cover = Cover::Idle;
    }

    pub fn thumbnail(&mut self, book: &Arc<dyn BookSource>, waker: Waker) -> Option<&Bitmap> {
        match &self.cover {
            Cover::Idle if book.metadata().cover_resource.is_some() => {
                let jobs = self.jobs.get_or_insert_with(start_worker);
                let (reply, rx) = bounded(1);
                let job = Job {
                    book: Arc::downgrade(book),
                    reply,
                    waker,
                };
                self.cover = if jobs.send(job).is_ok() {
                    Cover::Loading(rx)
                } else {
                    Cover::Finished(None)
                };
                None
            }
            Cover::Loading(rx) => {
                self.cover = match rx.try_recv() {
                    Ok(bitmap) => Cover::Finished(bitmap),
                    Err(TryRecvError::Disconnected) => Cover::Finished(None),
                    Err(TryRecvError::Empty) => return None,
                };
                self.bitmap()
            }
            _ => self.bitmap(),
        }
    }

    fn bitmap(&self) -> Option<&Bitmap> {
        match &self.cover {
            Cover::Finished(bitmap) => bitmap.as_ref(),
            _ => None,
        }
    }
}

fn start_worker() -> Sender<Job> {
    let (tx, rx) = unbounded::<Job>();
    let _ = thread::Builder::new()
        .name("sepia-cover".into())
        .spawn(move || {
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                let Some(book) = job.book.upgrade() else {
                    continue;
                };
                let cover = decode_cover_thumbnail(book.as_ref(), 140, 200)
                    .and_then(|(w, h, rgba)| Bitmap::from_rgba(w, h, rgba));
                if job.reply.send(cover).is_ok() {
                    job.waker.wake();
                }
            }
        });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_books_disconnects_the_old_thumbnail_reply() {
        let (reply, rx) = bounded(1);
        let mut loader = CoverLoader {
            jobs: None,
            cover: Cover::Loading(rx),
        };
        loader.reset();
        let image = Bitmap::from_rgba(1, 1, vec![0u8; 4]);
        assert!(reply.send(image).is_err());
        assert!(loader.bitmap().is_none());
    }
}
