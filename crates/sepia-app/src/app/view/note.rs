use std::sync::Arc;

use cpui::{Scrollbar, Ui};
use crossbeam_channel::{Receiver, bounded};

use super::SepiaApp;

pub(crate) struct Note {
    _token: Arc<()>,
    reply: Receiver<String>,
    pub(in crate::app) text: String,
}

impl SepiaApp {
    pub(super) fn open_note(&mut self, ui: &mut Ui<'_>, target: String) {
        let book = Arc::downgrade(&self.active_entry().book);
        let token = Arc::new(());
        let active = Arc::downgrade(&token);
        let (send, reply) = bounded(1);
        let waker = ui.waker();
        self.scheduler.interactive(move || {
            if active.strong_count() == 0 {
                return;
            }
            let Some(book) = book.upgrade() else { return };
            let text = book
                .load_footnote(&target)
                .unwrap_or_else(|_| "无法读取这条脚注".into());
            if active.strong_count() != 0 && send.send(text).is_ok() {
                waker.wake();
            }
        });
        self.note = Some(Note {
            _token: token,
            reply,
            text: "正在加载脚注…".into(),
        });
        ui.open_dialog("footnote");
    }

    pub(super) fn note_popup(&mut self, ui: &mut Ui<'_>) {
        let Some(note) = &mut self.note else {
            if ui.is_dialog_open("footnote") {
                ui.close_dialog("footnote");
            }
            return;
        };
        if let Ok(text) = note.reply.try_recv() {
            note.text = text;
        }
        ui.dialog("footnote").title("脚注").children(|ui| {
            let max_height = (ui.window_size().1 * 0.5).max(64.);
            ui.scroll()
                .w_fill()
                .max_h(max_height)
                .scrollbar(Scrollbar::Auto)
                .scrollbar_gutter()
                .children(|ui| {
                    ui.text(&note.text).w_fill().line_height(22);
                });
            ui.row().w_fill().justify_end().children(|ui| {
                if ui.button("返回正文").primary().clicked() {
                    ui.close_dialog("footnote");
                }
            });
        });
        if !ui.is_dialog_open("footnote") {
            self.note = None;
        }
    }
}
