use super::{PageTarget, SepiaApp};
use crate::search::{Search, Selection};
use cpui::{IconName, Key, Scrollbar, Ui};
use sepia_core::ReadingAnchor;

impl SepiaApp {
    pub(super) fn open_find(&mut self) {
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
        self.search = None;
    }

    pub(super) fn find_panel(&mut self, ui: &mut Ui<'_>, height: f32) {
        let Some(search) = &mut self.search else {
            return;
        };
        let entry = &self.books[self.active_book_idx];
        ui.row().w_fill().h(height).pl(42).pr(8).children(|ui| {
            let input = ui
                .text_input(&mut search.query)
                .w_fill()
                .icon(IconName::Search)
                .placeholder("搜索本书")
                .max_length(128)
                .clearable()
                .aria_label("搜索本书")
                .response();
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
        ui.row().w_fill().px(14).h(32).children(|ui| {
            ui.text(search.status()).text_sm().muted().truncate();
        });
        let mut selected = if !self.settings_view.visible() && ui.key_pressed(Key::Enter) {
            search.matches.first().map(|m| m.selection.clone())
        } else {
            None
        };
        let hover = ui.theme().secondary;
        ui.key(&search.query, |ui| {
            ui.list(search.matches.len())
                .row_height(76.)
                .fill()
                .scrollbar(Scrollbar::Auto)
                .scrollbar_gutter()
                .show(|ui, i| {
                    let hit = &search.matches[i];
                    let (_, row) = ui
                        .column()
                        .w_fill()
                        .h(74)
                        .px(12)
                        .gap(3)
                        .hover(|s| s.bg(hover))
                        .children_with_response(|ui| {
                            if ui
                                .button(hit.chapter.as_ref())
                                .w_fill()
                                .ghost()
                                .small()
                                .aria_label(format_args!("定位第 {} 处", i + 1))
                                .clicked()
                            {
                                selected = Some(hit.selection.clone());
                            }
                            ui.text(&hit.excerpt).text_sm().muted().line_clamp(2);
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
