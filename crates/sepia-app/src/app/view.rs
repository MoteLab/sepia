use cpui::{App, Color, FileDialog, Key, Scrollbar, Theme, Ui};
use sepia_core::{ThemeKind, TypographyConfig};

use super::{Accuracy, SepiaApp};
use crate::frame_log::Action;
use crate::presentation::ReadingMode;
use crate::session::PageTarget;

const TOOLBAR_H: f32 = 44.0;
pub(crate) const STATUSBAR_H: f32 = 30.0;
const TOC_DRAWER_W: f32 = 272.0;
const SETTINGS_PANEL_W: f32 = 252.0;
pub(crate) const DEFAULT_SIZE: (f32, f32) = (1040.0, 760.0);
pub(crate) const MIN_SIZE: (f32, f32) = (520.0, 420.0);

pub(crate) fn initial_client_size(work_width: f32, work_height: f32) -> (f32, f32) {
    (
        (work_width - 32.0)
            .floor()
            .clamp(MIN_SIZE.0, DEFAULT_SIZE.0),
        (work_height - 64.0)
            .floor()
            .clamp(MIN_SIZE.1, DEFAULT_SIZE.1),
    )
}

fn fit_initial_window(ui: &mut Ui<'_>) {
    if !ui.local_mut("first_frame", || true, std::mem::take) || ui.window_maximized() {
        return;
    }
    let Some(monitor) = ui
        .monitors()
        .iter()
        .find(|m| m.primary)
        .or_else(|| ui.monitors().first())
    else {
        return;
    };
    let area = monitor.work_area;
    let (width, height) = initial_client_size(area.w, area.h);
    if (width, height) != DEFAULT_SIZE {
        ui.set_window_size(width, height);
    }
}

impl SepiaApp {
    fn toolbar(&mut self, ui: &mut Ui<'_>, compact: bool) {
        if reader_button(ui, "目录", self.show_toc) {
            self.show_toc = !self.show_toc;
        }
        if reader_button(ui, "打开", false) {
            ui.show_file_dialog(
                "open-epub",
                FileDialog::open_file()
                    .title("打开 EPUB 电子书")
                    .filter("EPUB 电子书", &["epub"]),
            );
        }

        if self.is_sample_mode {
            if compact {
                let items: Vec<(usize, String)> = self
                    .books
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (i, b.label.clone()))
                    .collect();
                let refs: Vec<(usize, &str)> =
                    items.iter().map(|(i, s)| (*i, s.as_str())).collect();
                let mut index = self.active_book_idx;
                if ui.select(&mut index, &refs).small().changed() {
                    release_pointer_focus(ui);
                    self.switch_sample(index);
                }
            } else {
                for idx in 0..self.books.len() {
                    let label = self.books[idx].label.clone();
                    if reader_button(ui, &label, idx == self.active_book_idx) {
                        self.switch_sample(idx);
                    }
                }
            }
        } else {
            let book_title = self.active_entry().book.metadata().title.clone();
            ui.text(book_title).font_bold().truncate();
            if !compact
                && !self.chapter_title.is_empty()
                && self.chapter_title != self.active_entry().book.metadata().title
            {
                ui.text("·").muted();
                ui.text(&self.chapter_title).muted().truncate();
            }
        }

        ui.spacer();
        if reader_button(ui, "A-", false) {
            self.adjust_font_size(-2.0);
        }
        ui.text(format_args!("{:.0}px", self.typography.font_size));
        if reader_button(ui, "A+", false) {
            self.adjust_font_size(2.0);
        }

        if !compact {
            for theme in ThemeKind::ALL {
                if reader_button(ui, theme.label(), theme == self.theme) {
                    self.set_theme(theme);
                }
            }
        }

        if reader_button(ui, "排版", self.show_settings) {
            self.show_settings = !self.show_settings;
        }
    }

    fn toc_drawer(&mut self, ui: &mut Ui<'_>, panel_bg: Color, height: f32) {
        let entry = &self.books[self.active_book_idx];
        let metadata = entry.book.metadata();
        let author = metadata.authors.join(" / ");
        let cover = self
            .cover
            .thumbnail(&entry.book, &self.scheduler, ui.waker());
        let rows = &entry.flat_toc;
        let chapter_count = entry.book.spine().len();
        let mut clicked_row = None;

        ui.column()
            .w(TOC_DRAWER_W)
            .h(height)
            .p(12)
            .gap(10)
            .bg(panel_bg)
            .children(|ui| {
                // Book header with optional cover thumbnail.
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    if let Some(bmp) = cover {
                        let (cw, ch) = bmp.size();
                        let scale = (56.0 / cw.max(1) as f32).min(80.0 / ch.max(1) as f32);
                        let dw = (cw as f32 * scale).max(28.0);
                        let dh = (ch as f32 * scale).max(40.0);
                        ui.image(bmp).size(dw, dh).alt("书籍封面");
                    }
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(&metadata.title).font_bold().truncate();
                        if !author.is_empty() {
                            ui.text(&author).text_sm().muted().truncate();
                        }
                        ui.text(format_args!("共 {chapter_count} 章"))
                            .text_sm()
                            .muted();
                    });
                });

                ui.sidebar_label("目录");

                let row_height = 30.0 * ui.theme().text_scale;
                ui.key(entry.id.0, |ui| {
                    ui.list(rows.len())
                        .row_height(row_height)
                        .fill()
                        .scrollbar(Scrollbar::Auto)
                        .show(|ui, index| {
                            let row = &rows[index];
                            let indent = f32::from(row.depth) * 14.0;
                            ui.row().w_fill().pl(indent).items_center().children(|ui| {
                                if row.is_group() {
                                    ui.text(&row.title).font_bold().truncate();
                                    return;
                                }
                                let btn = ui.button(&row.title).small().w_fill();
                                let clicked = if row.selected(&self.session) {
                                    btn.primary().clicked()
                                } else {
                                    btn.ghost().clicked()
                                };
                                if clicked {
                                    release_pointer_focus(ui);
                                    clicked_row = Some(index);
                                }
                            });
                        });
                });
            });

        if let Some(row) = clicked_row {
            self.navigate_toc_row(row);
        }
    }

    fn settings_panel(&mut self, ui: &mut Ui<'_>, panel_bg: Color, height: f32) {
        let mut font_size = self.typography.font_size;
        let mut line_height = self.typography.line_height_ratio;
        let mut margin_x = self.typography.margin_x;
        let mut margin_y = self.typography.margin_y;
        let mut reset_clicked = false;
        let mut next_theme = self.theme;
        let mut next_mode = self.mode;

        ui.scroll()
            .w(SETTINGS_PANEL_W)
            .h(height)
            .p(14)
            .gap(12)
            .bg(panel_bg)
            .children(|ui| {
                ui.text("阅读模式").font_bold();
                ui.row().w_fill().gap(4).children(|ui| {
                    for (mode, label) in ReadingMode::CHOICES {
                        if reader_button(ui, label, mode == next_mode) {
                            next_mode = mode;
                        }
                    }
                });
                if next_mode.effective(self.viewport_phys.0, self.scale_factor) != next_mode {
                    ui.text("可用宽度不足，暂以单页显示").text_sm().muted();
                }
                ui.text("排版设置").font_bold();

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("字号").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{font_size:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut font_size, 12.0..=36.0).step(1.0);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("行距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{line_height:.2}")).text_sm().muted();
                    });
                    ui.slider(&mut line_height, 1.2..=2.2).step(0.05);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("左右页边距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{margin_x:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut margin_x, 16.0..=160.0).step(8.0);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("上下页边距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{margin_y:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut margin_y, 16.0..=100.0).step(8.0);
                });

                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text("阅读主题").text_sm();
                    ui.row().w_fill().gap(4).children(|ui| {
                        for theme in ThemeKind::ALL {
                            if reader_button(ui, theme.label(), theme == next_theme) {
                                next_theme = theme;
                            }
                        }
                    });
                });

                ui.spacer();
                if reader_button(ui, "恢复默认排版", false) {
                    reset_clicked = true;
                }
            });

        if reset_clicked {
            self.typography = TypographyConfig::default();
            self.request_reflow(Action::Reflow);
        } else {
            if (font_size - self.typography.font_size).abs() >= 0.5 {
                self.typography.font_size = font_size.round();
                self.request_reflow(Action::FontSize);
            }
            if (line_height - self.typography.line_height_ratio).abs() >= 0.01 {
                self.adjust_line_height(line_height);
            }
            if (margin_x - self.typography.margin_x).abs() >= 0.5 {
                self.adjust_margin_x(margin_x);
            }
            if (margin_y - self.typography.margin_y).abs() >= 0.5 {
                self.adjust_margin_y(margin_y);
            }
        }
        self.set_mode(next_mode);
        if next_theme != self.theme {
            self.set_theme(next_theme);
        }
    }
    pub(super) fn draw(&mut self, ui: &mut Ui<'_>) {
        if let Some(log) = &mut self.frame_log {
            log.begin(ui);
        }
        self.poll_calculation();
        fit_initial_window(ui);

        if let Some([path]) = ui.file_dialog_result("open-epub") {
            let chosen = path.clone();
            self.open_epub_file(&chosen);
        }

        if ui.key_pressed(Key::Escape) {
            self.show_toc = false;
            self.show_settings = false;
        }

        // Once navigation resumes, Space belongs to the page even if the last
        // toolbar action was made using Tab and Enter.
        let navigation = [
            Key::Right,
            Key::PageDown,
            Key::Down,
            Key::Space,
            Key::Left,
            Key::PageUp,
            Key::Up,
            Key::Home,
            Key::End,
            Key::WordLeft,
            Key::WordRight,
        ];
        if let Some(key) = navigation.into_iter().find(|&key| ui.key_pressed(key)) {
            ui.clear_focus();
            match key {
                Key::Home if self.session.page_count > 0 && self.session.chunk_index == 0 => {
                    self.session.set_page(0, 1);
                    self.schedule(Action::Jump);
                }
                Key::Home => {
                    self.jump_to_chapter(self.session.spine_index, None, PageTarget::START)
                }
                Key::End => {
                    self.jump_to_chapter(self.session.spine_index, None, PageTarget::LastPage)
                }
                Key::WordLeft => {
                    if self.session.spine_index > 0 {
                        self.jump_to_chapter(self.session.spine_index - 1, None, PageTarget::START);
                    }
                }
                Key::WordRight => {
                    if self.session.spine_index + 1 < self.active_entry().book.spine().len() {
                        self.jump_to_chapter(self.session.spine_index + 1, None, PageTarget::START);
                    }
                }
                Key::Up | Key::Down if self.session.scroll.is_some() => {
                    let line = self.typography.font_size * self.typography.line_height_ratio;
                    self.scroll_by(if key == Key::Up { -line } else { line });
                }
                Key::Left | Key::PageUp | Key::Up => self.turn_page(-1),
                _ => self.turn_page(1),
            }
        }

        let (win_w, win_h) = ui.window_size();
        let scale = ui.scale_factor();
        let toc_w = if self.show_toc { TOC_DRAWER_W } else { 0.0 };
        let settings_w = if self.show_settings {
            SETTINGS_PANEL_W
        } else {
            0.0
        };
        let vp_w_logical = (win_w - toc_w - settings_w).max(240.0);
        let vp_h_logical = (win_h - TOOLBAR_H - STATUSBAR_H).max(160.0);
        let vp_phys = (
            (vp_w_logical * scale).round().max(1.0) as u32,
            (vp_h_logical * scale).round().max(1.0) as u32,
        );

        self.set_viewport(vp_phys, scale);
        let mode = self.mode.effective(vp_phys.0, scale);
        if mode == ReadingMode::Scroll
            && ui.input().scroll != 0.0
            && let Some((x, y)) = ui.pointer()
            && (toc_w..win_w - settings_w).contains(&x)
            && (TOOLBAR_H..win_h - STATUSBAR_H).contains(&y)
        {
            self.scroll_by(ui.input().scroll);
        }

        let palette = self.theme.palette();
        let page_bg = rgba_to_color(palette.bg);
        let bar_bg = rgba_to_color(palette.bar);
        let panel_bg = rgba_to_color(palette.panel);
        let controls = Theme {
            foreground: rgba_to_color(palette.fg),
            muted_foreground: rgba_to_color(palette.muted),
            ..if self.theme == ThemeKind::Night {
                Theme::dark()
            } else {
                Theme::light()
            }
        }
        .with_accent(rgba_to_color(palette.accent));

        let spine_len = self.active_entry().book.spine().len();
        let page_fraction = match self.session.scroll {
            Some(pos) if pos.limit > 0 => f64::from(pos.offset) / f64::from(pos.limit),
            Some(_) => 1.0,
            None => (self.session.page_index + 1) as f64 / self.session.page_count.max(1) as f64,
        };
        let chapter_fraction =
            (self.session.chunk_index as f64 + page_fraction) / self.session.chunk_count as f64;
        let book_pct = self
            .active_entry()
            .progress(self.session.spine_index, chapter_fraction);
        let estimate = if self.active_entry().accuracy == Accuracy::Estimated {
            "约 "
        } else {
            ""
        };

        ui.with_theme(controls, |ui| {
            let compact = win_w < 740.0 * ui.theme().text_scale;
            ui.column().w_fill().h_fill().bg(page_bg).children(|ui| {
                ui.row()
                    .w_fill()
                    .h(TOOLBAR_H)
                    .px(12)
                    .gap(6)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| self.toolbar(ui, compact));

                ui.row()
                    .w_fill()
                    .h(vp_h_logical)
                    .bg(page_bg)
                    .children(|ui| {
                        if self.show_toc {
                            self.toc_drawer(ui, panel_bg, vp_h_logical);
                        }

                        // Main reading viewport (1:1 physical pixel bitmap)
                        ui.column()
                            .w(vp_w_logical)
                            .h(vp_h_logical)
                            .bg(page_bg)
                            .center()
                            .children(|ui| {
                                if let Some(err) = self.status_error.clone() {
                                    ui.text(err).muted();
                                } else if let Some(bitmap) = self.page_bitmap.clone() {
                                    let resp = ui
                                        .image(&bitmap)
                                        .size(vp_w_logical, vp_h_logical)
                                        .alt("Sepia reading page")
                                        .response();
                                    if let Some(log) = &mut self.frame_log {
                                        log.draw_page(ui);
                                    }
                                    if resp.clicked()
                                        && let Some((px, _)) = ui.pointer()
                                    {
                                        let r = resp.rect();
                                        let split = if mode == ReadingMode::Spread { 0.5 } else { 0.32 };
                                        if px < r.x + r.w * split {
                                            self.turn_page(-1);
                                        } else {
                                            self.turn_page(1);
                                        }
                                    }
                                } else {
                                    ui.text("正在排版渲染中…").muted();
                                }
                            });

                        if self.show_settings {
                            self.settings_panel(ui, panel_bg, vp_h_logical);
                        }
                    });

                // Bottom status bar
                ui.row()
                    .w_fill()
                    .h(STATUSBAR_H)
                    .px(14)
                    .gap(10)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| {
                        if reader_button(ui, "◀", false) {
                            self.turn_page(-1);
                        }
                        if self.session.page_count == 0 {
                            ui.text("排版中…").muted();
                        } else {
                            if self.session.chunk_count > 1 && !self.progress_error() {
                                ui.text(format_args!(
                                    "分片 {}/{}",
                                    self.session.chunk_index + 1,
                                    self.session.chunk_count
                                )).muted();
                            }
                            match mode {
                                ReadingMode::Scroll => ui.text(format_args!("滚动 {:.1}%", page_fraction * 100.0)),
                                ReadingMode::Spread => ui.text(format_args!("双页 {} / {}", self.session.page_index + 1, self.session.page_count)),
                                ReadingMode::Single => ui.text(format_args!("第 {} / {} 页", self.session.page_index + 1, self.session.page_count)),
                            };
                        }
                        if reader_button(ui, "▶", false) {
                            self.turn_page(1);
                        }
                        if spine_len > 1 && self.session.page_count > 0 && !self.progress_error() {
                            ui.text(format_args!(
                                "章节 {}/{} · {estimate}{:.1}%",
                                self.session.spine_index + 1,
                                spine_len,
                                book_pct
                            ))
                            .muted();
                        }

                        ui.spacer();

                        if self.progress_error() {
                            let message = if self.restore_failed {
                                "无法读取进度"
                            } else {
                                "阅读进度未保存"
                            };
                            ui.text(message).muted();
                            if reader_button(ui, "重试", false) {
                                self.retry_progress();
                            }
                            if self.close_failed && reader_button(ui, "仍然退出", false) {
                                ui.close_window();
                            }
                            return;
                        }
                        if win_w < 920.0 * ui.theme().text_scale {
                            ui.text(format_args!(
                                "B{}:@{} | DPI {:.0}%",
                                self.session.current_anchor.block_index,
                                self.session.current_anchor.byte_offset,
                                self.scale_factor * 100.0
                            ))
                            .muted();
                            return;
                        }

                        let layout_tag = if self.last_layout_reused {
                            "复用排版".to_string()
                        } else {
                            format!("排版 {:.1}ms", self.last_layout_us as f64 / 1000.0)
                        };
                        let render_tag = if self.last_from_cache {
                            "页缓存命中".to_string()
                        } else {
                            format!("光栅 {:.1}ms", self.last_render_us as f64 / 1000.0)
                        };

                        ui.text(format_args!(
                            "B{}:@{} | DPI {:.0}% ({}x{}) | {} | {} | 图 {:.1}MB 字 {:.0}KB 页 {:.1}MB",
                            self.session.current_anchor.block_index,
                            self.session.current_anchor.byte_offset,
                            self.scale_factor * 100.0,
                            self.viewport_phys.0,
                            self.viewport_phys.1,
                            layout_tag,
                            render_tag,
                            self.last_stats.image_bytes as f64 / (1024.0 * 1024.0),
                            self.last_stats.glyph_bytes as f64 / 1024.0,
                            self.last_stats.page_bytes as f64 / (1024.0 * 1024.0),
                        ))
                        .muted();
                    });
            });
        });

        if self.session.dirty {
            self.dispatch_render();
        } else if self.presented.is_some() {
            self.schedule_background(ui.waker());
        }
    }
}

fn reader_button(ui: &mut Ui<'_>, label: &str, selected: bool) -> bool {
    let button = ui.button(label).small();
    let clicked = if selected {
        button.primary().clicked()
    } else {
        button.ghost().clicked()
    };
    if clicked {
        release_pointer_focus(ui);
    }
    clicked
}

fn release_pointer_focus(ui: &mut Ui<'_>) {
    if ui.input().released {
        ui.clear_focus();
    }
}

fn rgba_to_color(rgba: [u8; 4]) -> Color {
    Color {
        r: rgba[0] as f32 / 255.0,
        g: rgba[1] as f32 / 255.0,
        b: rgba[2] as f32 / 255.0,
        a: rgba[3] as f32 / 255.0,
    }
}

pub(crate) struct EmptyWindow;

impl App for EmptyWindow {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        fit_initial_window(ui);
    }
}
