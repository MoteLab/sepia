use std::time::Duration;

use cpui::{FileDialog, Font, IconName, Scrollbar, Theme, Ui};

use super::{INSET, SepiaApp, TocLayout, icon_button, icon_control, release_pointer_focus};

const WIDTH: f32 = 291.0;
const PADDING: f32 = 8.0;

pub(super) fn panel_width(inner_w: f32) -> f32 {
    (inner_w - 320.0 - INSET)
        .clamp(210.0, WIDTH)
        .min(inner_w * 0.5)
        .round()
}

impl SepiaApp {
    pub(super) fn contents_panel(
        &mut self,
        ui: &mut Ui<'_>,
        width: f32,
        visible: f32,
        height: f32,
        toolbar_h: f32,
        extension: f32,
    ) {
        let current = if visible > 0.0 {
            self.current_toc_row()
        } else {
            None
        };
        let location =
            (self.show_toc && visible > 0.0).then_some((self.active_entry().id, current));
        // Only follow a new destination or a newly opened drawer. A reader
        // browsing elsewhere in the list must be able to scroll away freely.
        let reveal = ui.local_mut(
            "contents-location",
            || None,
            |last| std::mem::replace(last, location) != location,
        );
        if visible <= 0.0 {
            return;
        }
        let theme = ui.theme();
        let edge = INSET + visible;
        let radius = theme.radius_lg;
        // The reading card itself stays still. Only its two left corners
        // and the narrow gutter travel with the drawer.
        ui.column()
            .absolute()
            .left(edge)
            .top(INSET)
            .size(radius, radius)
            .bg(theme.background)
            .children(|ui| {
                ui.column()
                    .fill()
                    .rounded_tl(radius)
                    .bg_surface()
                    .children(|_| {});
            });
        ui.column()
            .absolute()
            .left(INSET)
            .top(INSET)
            .size(visible, height)
            .bg(theme.background)
            .overflow_hidden()
            .children_with_response(|ui| {
                ui.column()
                    .absolute()
                    .top(0)
                    .right(INSET)
                    .size(width, height)
                    .bg_surface()
                    .rounded_lg()
                    .disabled(!self.show_toc)
                    .children(|ui| {
                        if self.search.is_some() {
                            self.find_panel(ui, toolbar_h);
                            return;
                        }
                        if self.marks.is_some() {
                            self.bookmark_panel(ui, toolbar_h);
                            return;
                        }
                        let locate =
                            self.contents_header(ui, width, visible, toolbar_h, current.is_some());
                        self.contents_list(ui, height - toolbar_h, current, reveal || locate);
                    });
            });
        // Extend the paper into the status bar without changing the list's
        // clip (which would dirty every row along with the bottom strip).
        ui.column()
            .absolute()
            .left(INSET)
            .top(INSET + height - radius)
            .size(visible + radius, radius + extension)
            .bg(theme.background)
            .overflow_hidden()
            .children(|ui| {
                ui.column()
                    .absolute()
                    .right(INSET + radius)
                    .top(0)
                    .w(width)
                    .h_fill()
                    .rounded_b(radius)
                    .bg_surface()
                    .children(|_| {});
                ui.column()
                    .absolute()
                    .left(visible)
                    .top(0)
                    .w(2.0 * radius)
                    .h_fill()
                    .rounded_bl(radius)
                    .bg_surface()
                    .children(|_| {});
            });
    }

    fn contents_header(
        &self,
        ui: &mut Ui<'_>,
        width: f32,
        visible: f32,
        height: f32,
        can_locate: bool,
    ) -> bool {
        // Keep Open beside the fixed toggle. Fade each action in only
        // after it clears the preceding button.
        let left = PADDING + ui.theme().control_height + 2.0;
        let travel = width + INSET - visible;
        let fade = |start: f32| ((visible - start) / 40.0).clamp(0.0, 1.0);
        ui.row()
            .w_fill()
            .h(height)
            .pl(left + travel)
            .pr(PADDING)
            .when(!self.settings.system_title_bar, |row| row.drag_window())
            .children(|ui| {
                ui.row()
                    .opacity(fade(76.0))
                    .disabled(visible < 76.0)
                    .children(open_book_button);
                ui.spacer();
                ui.row()
                    .opacity(fade(112.0))
                    .disabled(visible < 112.0)
                    .children(|ui| {
                        can_locate && icon_button(ui, "定位到当前章节", IconName::Locate)
                    })
            })
    }

    fn contents_list(
        &mut self,
        ui: &mut Ui<'_>,
        height: f32,
        current: Option<usize>,
        reveal: bool,
    ) {
        let entry = &self.books[self.active_book_idx];
        let metadata = entry.book.metadata();
        let author = metadata.authors.join(" / ");
        let cover = self
            .cover
            .thumbnail(&entry.book, &self.scheduler, ui.waker());
        let rows = &entry.flat_toc;
        let chapter_count = entry.book.spine().len();
        let mut clicked_row = None;
        let theme = ui.theme();
        let row_h = 24.0 * theme.text_scale;
        let header_h = (72.0 * theme.text_scale).min(height * 0.4);
        let normal = Theme {
            row_height: row_h - 2.0,
            ..theme
        };
        let selected = Theme {
            muted: theme
                .surface
                .mix(theme.accent, if theme.is_dark() { 0.32 } else { 0.16 }),
            ..normal
        };
        ui.row().w_fill().h(header_h).px(16).gap(10).children(|ui| {
            if let Some(bitmap) = cover {
                let (cw, ch) = bitmap.size();
                let scale = (48.0 / cw as f32).min((header_h - 4.0) / ch as f32);
                ui.image(bitmap)
                    .size(cw as f32 * scale, ch as f32 * scale)
                    .alt("书籍封面");
            }
            ui.column().w_fill().gap(3).children(|ui| {
                ui.text(&metadata.title).font_semibold().truncate();
                if !author.is_empty() && header_h >= 60.0 {
                    ui.text(&author).text_sm().muted().truncate();
                }
                ui.text(format_args!("共 {chapter_count} 章"))
                    .text_sm()
                    .muted();
            });
        });
        ui.column().fill().p(PADDING).gap(PADDING).children(|ui| {
            ui.separator();
            ui.key(entry.id, |ui| {
                let list = ui
                    .list(rows.len())
                    .row_height(row_h)
                    .fill()
                    .scrollbar(Scrollbar::Auto)
                    .scrollbar_gutter()
                    .show(|ui, index| {
                        let row = &rows[index];
                        let indent = f32::from(row.depth) * 16.0;
                        ui.row().w_fill().h(row_h).pl(indent).children(|ui| {
                            if row.is_group() {
                                ui.text(&row.title).offset(8, 0).font_semibold().truncate();
                                return;
                            }
                            let style = if current == Some(index) {
                                selected
                            } else {
                                normal
                            };
                            let mut choice = current;
                            let response = ui.with_theme(style, |ui| {
                                ui.sidebar_item(&mut choice, Some(index), &row.title)
                                    .response()
                            });
                            if response.hovered()
                                && ui
                                    .font_system()
                                    .measure(Font::ui(theme.font_size), &row.title)
                                    > response.rect().w - 16.0
                            {
                                ui.tooltip_with(&response, &row.title)
                                    .delay(Duration::from_millis(500));
                            }
                            if response.clicked() || response.changed() {
                                release_pointer_focus(ui);
                                clicked_row = Some(index);
                            }
                        });
                    });
                if reveal && let Some(index) = current {
                    let list_h = height - header_h - 3.0 * PADDING - 1.0;
                    let rows_above = (list_h / row_h) as usize / 2;
                    ui.set_top_row(&list, index.saturating_sub(rows_above), 0);
                }
            });
        });
        if let Some(index) = clicked_row {
            self.navigate_toc_row(index);
            if self.settings.toc_layout == TocLayout::Overlay {
                self.show_toc = false;
            }
        }
    }
}

fn open_book_button(ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let icons = Theme {
        foreground: theme.muted_foreground,
        ..theme
    };
    if ui.with_theme(icons, |ui| {
        icon_control(ui, "打开", IconName::FolderOpen).clicked()
    }) {
        release_pointer_focus(ui);
        choose_book(ui);
    }
}

pub(super) fn choose_book(ui: &mut Ui<'_>) {
    ui.show_file_dialog(
        "open-epub",
        FileDialog::open_file()
            .title("打开 EPUB 电子书")
            .filter("EPUB 电子书", &["epub"]),
    );
}
