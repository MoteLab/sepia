//! An accepted reading action must settle before the library barrier. Neither
//! a busy database nor a slow config file may block the native event loop.
use crossbeam_channel::{Receiver, TryRecvError, bounded};

use super::{SepiaApp, Windows, library::Client, progress::ProgressWriter};

pub(super) enum Closing {
    Draining,
    Saving(Receiver<Save>),
}

pub(super) struct Save {
    windows: Windows,
    library: Option<Client>,
    progress: Option<ProgressWriter>,
    error: Option<&'static str>,
}

impl SepiaApp {
    pub(super) fn request_close(&mut self) {
        if self.closing.is_some() {
            return;
        }
        self.opening = None;
        self.close_error = self
            .notice
            .filter(|msg| *msg == super::library::SOURCE_CHANGED);
        self.closing = Some(Closing::Draining);
        self.set_toc_sliding(false);
        self.drain_navigation();
    }

    fn drain_navigation(&mut self) {
        if self.navigation_in_flight() && self.worker_tx.is_some() && self.viewport_phys != (0, 0) {
            if self.session.dirty {
                self.dispatch_render();
            }
            return;
        }
        let (send, receive) = bounded(1);
        self.closing = Some(Closing::Saving(receive));
        self.settings_result = None;
        let file = self.settings_file.clone();
        let mut save = Save {
            windows: std::mem::take(&mut self.windows),
            library: self.library.take(),
            progress: self.progress.take(),
            error: None,
        };
        let settings = self.settings.clone();
        let waker = self.waker.clone();
        self.scheduler.interactive(move || {
            if let Some(file) = file
                && file.save(&settings).is_err()
            {
                save.error = Some("设置未能保存到本地");
            }
            if save.windows.save().is_err() {
                save.error = Some("窗口尺寸未能保存到本地");
            }
            if let Some(client) = &save.library
                && !client.flush()
            {
                save.error = Some("书库读写失败");
            }
            if let Some(writer) = &save.progress
                && !writer.flush()
            {
                save.error = Some("阅读进度未保存");
            }
            if send.send(save).is_ok()
                && let Some(wake) = waker
            {
                wake.wake();
            }
        });
    }

    /// Return true only when every writer has acknowledged the barrier.
    pub(super) fn poll_close(&mut self) -> bool {
        match &self.closing {
            Some(Closing::Draining) => {
                self.poll_library();
                self.poll_render_results();
                self.drain_navigation();
                return false;
            }
            Some(Closing::Saving(receive)) => match receive.try_recv() {
                Ok(save) => {
                    self.windows = save.windows;
                    self.library = save.library;
                    self.progress = save.progress;
                    self.close_error = save.error.or(self.close_error);
                    // Verification can finish while the window is waiting on
                    // the barrier. Never acknowledge a discarded position.
                    self.poll_library();
                    if self.restore_failed && self.library.is_some() {
                        self.close_error = Some(super::library::SOURCE_CHANGED);
                    }
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.close_error = Some("保存任务意外中断");
                }
            },
            None => return false,
        }
        self.closing = None;
        self.close_error.is_none()
    }
}
