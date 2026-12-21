use super::{PageTarget, SepiaApp, icon_button, toolbar_button};
use crate::app::library::MarkEdit;
use cpui::{IconName, Scrollbar, Ui};
use crossbeam_channel::Receiver;
use sepia_storage::Bookmark;

pub(crate) struct Marks {
    loading: Receiver<Vec<Bookmark>>,
    rows: Vec<Bookmark>,
}

impl SepiaApp {
    pub(super) fn can_bookmark(&self) -> bool {
        self.library.is_some() && !self.is_sample_mode && !self.restore_failed
    }

    fn mark_request(&mut self, edit: MarkEdit) {
        if let Some(client) = &self.library {
            let loading = client.marks(self.active_entry().id, edit);
            self.marks = Some(Marks {
                loading,
                rows: Vec::new(),
            });
        }
    }

    pub(super) fn open_marks(&mut self, add: bool) {
        self.search = None;
        self.show_toc = true;
        if add && self.page_bitmap.is_some() {
            self.mark_request(MarkEdit::Add(
                self.session.current_anchor.clone(),
                self.chapter_title.clone(),
            ));
        } else {
            self.mark_request(MarkEdit::List);
        }
    }

    pub(super) fn bookmark_panel(&mut self, ui: &mut Ui<'_>, height: f32) {
        let mut add = false;
        ui.row()
            .w_fill()
            .h(height)
            .pl(46)
            .pr(8)
            .gap(4)
            .children(|ui| {
                ui.text("书签").font_semibold().truncate();
                ui.spacer();
                if self.page_bitmap.is_some() {
                    add = toolbar_button(ui, "添加书签", IconName::Plus);
                }
            });
        if add {
            self.open_marks(true);
        }
        let marks = self.marks.as_mut().unwrap();
        if let Ok(rows) = marks.loading.try_recv() {
            marks.rows = rows;
        }
        if marks.rows.is_empty() {
            ui.column().fill().center().gap(8).children(|ui| {
                ui.icon(IconName::Bookmark).size(24);
                ui.text("还没有书签").muted();
                if self.page_bitmap.is_some() && ui.button("收藏当前位置").small().clicked() {
                    self.open_marks(true);
                }
            });
            return;
        }
        let mut jump = None;
        let hover = ui.theme().secondary;
        let mut delete = None;
        ui.list(marks.rows.len())
            .row_height(68.)
            .fill()
            .scrollbar(Scrollbar::Auto)
            .show(|ui, i| {
                let mark = &marks.rows[i];
                ui.key(mark.id, |ui| {
                    let (_, row) = ui
                        .row()
                        .w_fill()
                        .h(66)
                        .px(8)
                        .hover(|s| s.bg(hover))
                        .children_with_response(|ui| {
                            ui.column().w_fill().gap(2).children(|ui| {
                                if ui.button(&mark.chapter).w_fill().small().ghost().clicked() {
                                    jump = Some(mark.anchor.clone());
                                }
                                ui.text(&mark.excerpt).text_sm().muted().truncate();
                            });
                            if icon_button(ui, "删除书签", IconName::Trash) {
                                delete = Some(mark.id);
                            }
                        });
                    if row.clicked() {
                        jump = Some(mark.anchor.clone());
                    }
                });
            });
        if let Some(id) = delete {
            self.mark_request(MarkEdit::Delete(id));
        } else if let Some(anchor) = jump
            && let Some(index) = self
                .active_entry()
                .book
                .spine_index_for_href(&anchor.spine_href)
        {
            self.jump_to_chapter(
                index,
                None,
                PageTarget::Anchor {
                    anchor,
                    preserve_exact: false,
                },
            );
            self.show_toc = false;
        }
    }
}
