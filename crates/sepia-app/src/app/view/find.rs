use super::{PageTarget, SepiaApp};
use crate::search::{Search, Selection};
use cpui::{IconName, Scrollbar, Ui};
use sepia_core::ReadingAnchor;

impl SepiaApp {
    pub(super) fn open_find(&mut self) {
        if !self.show_toc {
            self.search = None;
        }
        self.marks = None;
        self.show_toc = true;
        self.search.get_or_insert_with(Search::default).focus = true;
    }

    pub(super) fn select_match(&mut self, selected: Selection) {
        let item = &self.active_entry().book.spine()[selected.spine];
        let anchor = ReadingAnchor::at(&item.href, selected.block, selected.bytes.start);
        self.jump_to_chapter(
            selected.spine,
            None,
            PageTarget::Anchor {
                anchor,
                preserve_exact: false,
            },
        );
        self.regions.highlights.clear();
        self.selection = Some(selected);
        self.show_toc = false;
        if let Some(search) = &mut self.search {
            search.cancel();
        }
    }

    pub(super) fn find_panel(&mut self, ui: &mut Ui<'_>, height: f32) {
        let Some(search) = &mut self.search else {
            return;
        };
        let entry = &self.books[self.active_book_idx];
        let mut submitted = false;
        ui.row().w_fill().h(height).pl(46).pr(12).children(|ui| {
            let input = ui
                .text_input(&mut search.query)
                .w_fill()
                .icon(IconName::Search)
                .placeholder("搜索本书")
                .max_length(128)
                .clearable()
                .aria_label("搜索本书")
                .response();
            submitted = input.submitted();
            if std::mem::take(&mut search.focus) {
                ui.focus(&input);
            }
            if input.changed() {
                self.selection = None;
                self.regions.highlights.clear();
                search.start(
                    self.scheduler.shared.clone(),
                    entry.id,
                    &entry.book,
                    ui.waker(),
                );
            }
        });
        search.poll();
        ui.row().w_fill().px(18).h(32).children(|ui| {
            ui.text(search.status()).text_sm().muted().truncate();
        });
        ui.separator();
        let mut selected = if !self.settings_view.visible() && submitted {
            search.matches.first().map(|m| m.selection.clone())
        } else {
            None
        };
        let theme = ui.theme();
        let hover = theme.secondary;
        let highlight = theme
            .surface
            .mix(theme.accent, if theme.is_dark() { 0.36 } else { 0.19 });
        let row_height = 86. * theme.text_scale;
        ui.key(&search.query, |ui| {
            ui.list(search.matches.len())
                .row_height(row_height)
                .fill()
                .scrollbar(Scrollbar::Auto)
                .scrollbar_gutter()
                .show(|ui, i| {
                    let hit = &search.matches[i];
                    let (_, row) = ui
                        .column()
                        .w_fill()
                        .h(row_height - 2.)
                        .px(16)
                        .py(6)
                        .gap(4)
                        .overflow_hidden()
                        .hover(|s| s.bg(hover))
                        .children_with_response(|ui| {
                            let label = format!("定位第 {} 处", i + 1);
                            if super::drawer_action(ui, &label, row_height - 2.) {
                                selected = Some(hit.selection.clone());
                            }
                            ui.row().w_fill().gap(8).children(|ui| {
                                ui.text(hit.chapter.as_ref())
                                    .w_fill()
                                    .truncate()
                                    .font_semibold();
                                ui.text(i + 1).text_sm().muted().tabular_nums(true);
                            });
                            let (before, text, after) = hit.excerpt_parts();
                            ui.rich_text::<()>(|t| {
                                t.text(before).muted();
                                t.text(text).font_bold().bg(highlight);
                                t.text(after).muted();
                            })
                            .w_fill()
                            .line_clamp(2);
                        });
                    if row.clicked() {
                        selected = Some(hit.selection.clone());
                    }
                });
        });
        if let Some(hit) = selected {
            ui.clear_focus();
            self.select_match(hit);
        }
    }
}
