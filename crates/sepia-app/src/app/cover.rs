//! Lazy, user-requested thumbnail lookup.
use std::sync::Arc;

use cpui::{Bitmap, Waker};
use crossbeam_channel::{Receiver, TryRecvError, bounded};
use sepia_core::BookSource;

use crate::scheduler::Scheduler;
use crate::worker::decode_cover_thumbnail;

#[derive(Default)]
enum Cover {
    #[default]
    Idle,
    Loading(Receiver<Option<Bitmap>>),
    Finished(Option<Bitmap>),
}

#[derive(Default)]
pub(super) struct CoverLoader {
    cover: Cover,
}

impl CoverLoader {
    pub fn reset(&mut self) {
        // Dropping this book's receiver also discards any late reply.
        self.cover = Cover::Idle;
    }

    pub fn thumbnail(
        &mut self,
        book: &Arc<dyn BookSource>,
        scheduler: &Scheduler,
        waker: Waker,
    ) -> Option<&Bitmap> {
        match &self.cover {
            Cover::Idle if book.metadata().cover_resource.is_some() => {
                let (reply, rx) = bounded(1);
                let book = Arc::downgrade(book);
                scheduler.interactive(move || {
                    let Some(book) = book.upgrade() else {
                        return;
                    };
                    let cover = decode_cover_thumbnail(book.as_ref(), 140, 200)
                        .and_then(|(w, h, rgba)| Bitmap::from_rgba(w, h, rgba));
                    if reply.send(cover).is_ok() {
                        waker.wake();
                    }
                });
                self.cover = Cover::Loading(rx);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_books_disconnects_the_old_thumbnail_reply() {
        let (reply, rx) = bounded(1);
        let mut loader = CoverLoader {
            cover: Cover::Loading(rx),
        };
        loader.reset();
        let image = Bitmap::from_rgba(1, 1, vec![0u8; 4]);
        assert!(reply.send(image).is_err());
        assert!(loader.bitmap().is_none());
    }
}
