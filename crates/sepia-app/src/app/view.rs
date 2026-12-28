mod contents;
mod find;
mod marks;
mod note;
pub(super) use note::Note;
mod shelf;
pub(super) use marks::Marks;
pub(super) use shelf::{Shelf, ShelfCache};
mod settings;
mod theme_tile;

pub(super) use settings::SettingsView;

use cpui::{
    App, Button, Color, Edges, Element, Font, FontWeight, Gradient, IconName, Key, Motion, Place,
    Rect, Shortcut, Theme, Ui,
};
use sepia_core::ThemeKind;

use super::{Accuracy, SepiaApp, settings::TocLayout};
use crate::presentation::ReadingMode;
use crate::session::{PageTarget, Turn};

const INSET: f32 = 6.0;
pub(super) const PAGE: u32 = 1;
const TOOLBAR_H: f32 = 40.0;
const TOOLBAR_GAP: f32 = 2.0;
pub(crate) const STATUSBAR_H: f32 = 26.0;
pub(crate) const DEFAULT_SIZE: (f32, f32) = (1040.0, 760.0);
pub(crate) const MIN_SIZE: (f32, f32) = (520.0, 420.0);

fn contents_shortcut() -> Shortcut {
    Shortcut::command('b')
}

fn settings_shortcut() -> Shortcut {
    Shortcut::command(',')
}

/// Snap the remaining distance to device pixels. At fractional DPI this
/// preserves the final glyph positions for the entire slide.
fn transition(ui: &mut Ui<'_>, key: &'static str, show: bool, length: f32) -> f32 {
    let fraction = ui.animate_with(key, f32::from(show), Motion::new(0.2).ease_in_out());
    let scale = ui.scale_factor();
    let remaining = ((1.0 - fraction) * length * scale).round();
    if remaining >= (length * scale).round() {
        0.0
    } else {
        length - remaining / scale
    }
}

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

pub(super) fn fit_initial_window(ui: &mut Ui<'_>, requested: (f32, f32)) {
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
    let (width, height) = if requested == DEFAULT_SIZE {
        initial_client_size(area.w, area.h)
    } else {
        (
            requested.0.min(area.w - 32.).max(MIN_SIZE.0),
            requested.1.min(area.h - 64.).max(MIN_SIZE.1),
        )
    };
    if (width, height) != requested {
        ui.set_window_size(width, height);
    }
}

impl SepiaApp {
    pub(super) fn draw(&mut self, ui: &mut Ui<'_>) {
        if let Some(log) = &mut self.frame_log {
            log.begin(ui);
        }
        if self.opening.is_some() && self.poll_open(ui.waker()) {
            ui.set_title(self.window_title());
        }
        self.poll_settings();
        self.windows.observe(ui);
        // The reader follows the displayed bitmap until a repaint arrives.
        // The shelf has no page to wait for, even when returning from a book.
        let kind = self.display_theme();
        let motion = self.settings.motion;
        apply_theme(ui, kind, motion);
        let footer_h = STATUSBAR_H.max(ui.theme().control_height_sm + 2.0);
        ui.set_toast_insets(Edges {
            bottom: footer_h,
            ..Edges::default()
        });
        if let Some(message) = self.notice.take() {
            ui.toast(message).warning();
        }
        let modal = self.settings_view.visible();
        let accept_files = !modal && self.note.is_none();
        self.handle_files(ui, accept_files);
        let shelf = self.shelf.is_some();
        let mut theme = ui.theme();
        if modal {
            // The scrim supplies the dimming for the entire background.
            theme.disabled_opacity = 1.0;
        }
        ui.with_theme(theme, |ui| {
            ui.column().fill().disabled(modal).children(|ui| {
                if shelf {
                    self.shelf_window(ui);
                } else {
                    self.draw_reader(ui);
                }
            });
        });
        if accept_files && ui.files_hovering() {
            self.drop_overlay(ui);
        }
        let layout = self.session.gens.layout;
        self.settings_popup(ui);
        let current = self.display_theme();
        if current != kind || self.settings.motion != motion {
            apply_theme(ui, current, self.settings.motion);
        }
        if self.opening.is_some() && (shelf || self.page_bitmap.is_some()) {
            ui.overlay(Place::Fill).center().children(|ui| {
                let line = ui.theme().border;
                ui.row()
                    .bg_surface()
                    .border(1, line)
                    .rounded_lg()
                    .px(18)
                    .py(10)
                    .children(|ui| {
                        ui.text("正在打开…").muted();
                    });
            });
        }
        if shelf || self.shelf.is_some() || !self.has_book() {
            return;
        }
        // A toolbar action in this pass can replace the book after the
        // page was declared. Only time a bitmap that still reaches paint.
        if self.page_bitmap.is_some()
            && let Some(log) = &mut self.frame_log
        {
            log.draw_page(ui);
        }
        if self.session.gens.layout != layout {
            // Settings are drawn last. Recompute the viewport with the new
            // typography before sending work, especially with a line-width cap.
            ui.request_repaint();
        } else if self.session.dirty {
            self.dispatch_render();
        } else if self.presented.is_some() {
            self.schedule_background(ui.waker());
        }
    }

    fn display_theme(&self) -> ThemeKind {
        if self.shelf.is_some() {
            self.settings.theme
        } else {
            self.page_theme.unwrap_or(self.settings.theme)
        }
    }

    fn drop_overlay(&self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        let import =
            self.shelf.is_some() && self.library.as_ref().is_some_and(|client| !client.failed());
        let message = if import {
            "松开以导入 EPUB 到书架"
        } else {
            "松开以打开 EPUB"
        };
        ui.overlay(Place::Fill)
            .center()
            .bg(theme.scrim.alpha(theme.scrim.a * 0.5))
            .children(|ui| {
                ui.row()
                    .px(24)
                    .py(16)
                    .gap(10)
                    .bg_surface()
                    .border(2, theme.accent)
                    .rounded_lg()
                    .children(|ui| {
                        ui.icon(IconName::FolderOpen)
                            .size(20)
                            .text_color(theme.accent);
                        ui.text(message).font_semibold();
                    });
            });
    }

    fn handle_files(&mut self, ui: &mut Ui<'_>, accept_input: bool) {
        if accept_input && ui.shortcut_pressed(Shortcut::command('n')) {
            self.open_in_new_window(None);
        }
        let library = self.library.as_ref().filter(|client| !client.failed());
        let import = self.shelf.is_some() && library.is_some();
        if accept_input && ui.shortcut_pressed(Shortcut::command('o')) {
            if import {
                shelf::import_books(ui);
            } else {
                contents::choose_book(ui);
            }
        }

        // A chooser can outlive the view that opened it. Its result lasts one frame.
        let mut paths = ui
            .file_dialog_result("import-epub")
            .unwrap_or_default()
            .to_vec();
        let mut open = ui
            .file_dialog_result("open-epub")
            .and_then(|paths| paths.first())
            .cloned();
        if accept_input && !ui.dropped_files().is_empty() {
            let mut dropped_epubs = Vec::new();
            let mut ignored = 0usize;
            for path in ui.dropped_files() {
                if path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("epub"))
                {
                    dropped_epubs.push(path.clone());
                } else {
                    ignored += 1;
                }
            }
            if dropped_epubs.is_empty() && ignored > 0 {
                self.notice = Some("仅支持打开或导入 EPUB 文件");
            } else if import {
                paths.extend(dropped_epubs);
                if ignored > 0 {
                    self.notice = Some("已忽略非 EPUB 文件");
                }
            } else {
                let mut iter = dropped_epubs.into_iter();
                if open.is_none() {
                    open = iter.next();
                }
                if library.is_some() {
                    paths.extend(iter);
                }
            }
        }
        if !paths.is_empty() {
            if let Some(client) = library {
                let update = client.import(paths);
                if let Some(shelf) = &mut self.shelf {
                    shelf.track_import(update);
                }
            } else if open.is_none() {
                open = paths.into_iter().next();
            }
        }
        if let Some(path) = open.as_deref() {
            self.open_epub_file(path);
            ui.waker().wake();
        }
    }

    fn draw_reader(&mut self, ui: &mut Ui<'_>) {
        self.poll_calculation();
        let shortcuts = self.note.is_none() && !self.settings_view.visible() && self.has_book();
        if shortcuts && ui.key_pressed(Key::Escape) {
            self.show_toc = false;
            ui.clear_focus();
            self.selection = None;
            self.regions.highlights.clear();
        }
        if shortcuts && ui.shortcut_pressed(Shortcut::command('f')) {
            self.open_find();
        }
        if shortcuts && ui.shortcut_pressed(Shortcut::command('d')) && self.can_bookmark() {
            self.open_marks(true);
        }
        if shortcuts && (!self.show_toc || self.search.is_none()) {
            self.reader_keys(ui);
        }
        self.reader_window(ui);
        self.note_popup(ui);
    }

    fn reader_keys(&mut self, ui: &mut Ui<'_>) {
        if ui.shortcut_pressed(Shortcut::command('='))
            || ui.shortcut_pressed(Shortcut::command('+'))
        {
            self.adjust_font_size(1.0);
            return;
        }
        if ui.shortcut_pressed(Shortcut::command('-')) {
            self.adjust_font_size(-1.0);
            return;
        }
        if ui.shortcut_pressed(Shortcut::command('0')) {
            let default = sepia_core::TypographyConfig::default().font_size;
            self.adjust_font_size(default - self.settings.typography.font_size);
            return;
        }
        if ui.shortcut_pressed(Shortcut::new(Key::Space).shift()) {
            ui.clear_focus();
            self.turn_page(-1);
            return;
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
        // Winit can deliver several taps, including reversals, in one frame.
        let mut used = false;
        for &key in &ui.input().keys {
            if !navigation.contains(&key) || !ui.key_pressed(key) {
                continue;
            }
            used = true;
            match key {
                Key::Home => self.relative_turn(Turn::ChapterStart(0)),
                Key::End => self.relative_turn(Turn::ChapterEnd),
                Key::WordLeft => self.relative_turn(Turn::ChapterStart(-1)),
                Key::WordRight => self.relative_turn(Turn::ChapterStart(1)),
                Key::Up | Key::Down if self.settings.mode == ReadingMode::Scroll => {
                    let line = self.settings.typography.font_size
                        * self.settings.typography.line_height_ratio;
                    self.relative_turn(Turn::Line(if key == Key::Up { -line } else { line }));
                }
                Key::Left | Key::PageUp | Key::Up => self.turn_page(-1),
                _ => self.turn_page(1),
            }
        }
        if used {
            ui.clear_focus();
        }
    }

    fn reader_window(&mut self, ui: &mut Ui<'_>) {
        let (width, height) = ui.window_size();
        let theme = ui.theme();
        let toolbar_h = TOOLBAR_H.max(theme.control_height + 8.0);
        // Progress recovery actions must remain available even with the bar hidden.
        let status = self.settings.status_bar || self.progress_error();
        // The status bar occupies the bottom margin. Hiding it extends the
        // paper background without resizing or repaginating the reading surface.
        let footer_h = STATUSBAR_H.max(theme.control_height_sm + 2.0);
        let footer_travel = footer_h - INSET;
        let extension = transition(ui, "status-bar", !status, footer_travel);
        let opacity = 1.0 - extension / footer_travel;
        let gear = Rect::new(
            width - 34.0,
            height - footer_h - INSET * (1.0 - opacity),
            26.0,
            footer_h,
        );
        let page_top = INSET + toolbar_h;
        let page_h = (height - page_top - footer_h).max(1.0);
        let panel_h = toolbar_h + page_h;
        let buttons_w = if self.has_book() {
            self.contents_toggle(ui, toolbar_h)
        } else {
            8.
        };
        let inner_w = (width - 2.0 * INSET).max(1.0);
        let sidebar_w = contents::panel_width(inner_w);
        let drawer_travel = sidebar_w + INSET;
        let visible = transition(ui, "contents", self.show_toc, drawer_travel);
        if !self.show_toc {
            // A closing drawer must show its own rows until the last frame.
            // Stop background work immediately and keep only the visible list.
            if visible <= 0. {
                self.search = None;
            } else if let Some(search) = &mut self.search {
                search.cancel();
            }
        }
        let paper = Rect::new(INSET, page_top, inner_w, page_h);
        let scale = ui.scale_factor();
        let origin = self.position_page(paper, scale, drawer_travel, visible);
        let mode = self.settings.mode.effective(self.viewport_phys.0, scale);
        let radius = theme.radius_lg;
        ui.column().fill().bg(theme.background).children(|ui| {
            // Extend only the bottom edge of the paper behind the fading bar.
            // The page, its clip and the background under it stay stationary.
            ui.column()
                .absolute()
                .left(INSET)
                .top(height - footer_h - radius)
                .size(inner_w, radius + extension)
                .rounded_b(radius)
                .when(extension > 0.0, |row| row.bg_surface())
                .children(|_| {});
            // Declare the page before variable-length controls and the drawer.
            // CPUI compares successive paint lists in tree order.
            ui.column()
                .absolute()
                .left(INSET)
                .top(INSET)
                .size(inner_w, panel_h)
                .rounded_lg()
                .bg_surface()
                .overflow_hidden()
                .children(|ui| {
                    ui.column()
                        .absolute()
                        .top(toolbar_h)
                        .left(0)
                        .size(inner_w, page_h)
                        .children(|ui| self.reading_page(ui, mode, origin, visible, gear));
                    ui.row()
                        .absolute()
                        .left(0)
                        .top(0)
                        .size(inner_w, toolbar_h)
                        .when(!self.settings.system_title_bar, |row| row.drag_window())
                        .children(|ui| {
                            ui.row()
                                .absolute()
                                .left(12.)
                                .right(12.)
                                .bottom(0.)
                                .h(1.)
                                .bg(theme.border)
                                .children(|_| {});
                        });
                });
            // Disable interactions during exit without CPUI dimming the icons
            // on top of the transition's own opacity.
            let sliding = Theme {
                disabled_opacity: 1.0,
                ..theme
            };
            ui.with_theme(sliding, |ui| {
                self.contents_panel(ui, sidebar_w, visible, panel_h, toolbar_h, extension);
                // Tab follows declaration order. Keep Open and the chapters
                // directly after the toggle, ahead of the window buttons.
                let start = buttons_w.max(visible + 8.0);
                ui.key("toolbar", |ui| self.toolbar(ui, inner_w, start, toolbar_h));
                // Keep the optional controls after the list so removing them
                // cannot reset its scroll position or invalidate every row.
                if opacity > 0.0 {
                    let bar = Rect::new(
                        INSET,
                        height - footer_h + extension,
                        gear.x - 2.0 * INSET,
                        footer_h,
                    );
                    ui.key("status", |ui| {
                        self.status_bar(ui, mode, bar, opacity, status)
                    });
                }
            });
            ui.key("settings", |ui| self.settings_button(ui, gear));
        });
    }

    /// Request the final layout once and move the current bitmap with the drawer.
    fn position_page(&mut self, paper: Rect, scale: f32, travel: f32, visible: f32) -> (f32, f32) {
        self.page_clip_left = paper.x + visible;
        let reflow = self.settings.toc_layout == TocLayout::Reflow;
        let reserved = if reflow && self.show_toc { travel } else { 0.0 };
        let offset = if reflow { visible } else { 0.0 };
        // Match CPUI's independent rounding of the two physical edges.
        let px = |x: f32| (x * scale).round() as u32;
        let right = px(paper.right());
        let span = |inset| right.saturating_sub(px(paper.x + inset)).max(1);
        let available = span(reserved);
        let limit = self.settings.page_width_limit(available, scale);
        let width = available.min(limit);
        let height = (px(paper.bottom()) - px(paper.y)).max(1);
        // Drain the previous request under its own animation state, including
        // a reversal that returns to the start within a single frame.
        self.set_viewport((width, height), scale);
        self.set_toc_sliding(offset != reserved);

        // Center in the space visible now. A pending font or line-width
        // change must not reposition the old page before its replacement.
        let edge = px(paper.x + offset);
        let shown = self.page_bitmap.as_ref().map_or(width, |p| p.size().0);
        if shown == width {
            self.page_width_limit = limit;
        }
        let extra = span(offset).saturating_sub(self.page_width_limit);
        let mut left = (edge + extra / 2) as f32;
        let mut top = 0.0;
        if reflow && (self.toc_sliding || shown != width) {
            // Margins shrink in a narrow pane. Move the text origin, including
            // its margins, so it doesn't snap back when the bitmap is swapped.
            let full = self.settings.page_insets(false, span(0.0), height, scale);
            let docked = self.settings.page_insets(true, span(travel), height, scale);
            if full.width != docked.width && (shown == full.width || shown == docked.width) {
                let from = if shown == full.width { 0.0 } else { travel };
                let delta = (visible - from) / travel;
                let padding = (span(from) - shown) / 2;
                left = (edge + padding) as f32 + ((docked.x - full.x) * delta).round();
                top = ((docked.y - full.y) * delta).round();
            }
        }
        (left / scale - paper.x, top / scale)
    }

    // Keep the toggle fixed so a transition can be reversed in place.
    fn contents_toggle(&mut self, ui: &mut Ui<'_>, toolbar_h: f32) -> f32 {
        let theme = ui.theme();
        let y = INSET + (toolbar_h - theme.control_height) / 2.0;
        ui.overlay(Place::At(INSET + 8.0, y)).children(|ui| {
            ui.with_theme(toolbar_icons(theme), |ui| {
                let (icon, action, key) = if self.show_toc {
                    (IconName::Sidebar, "收起目录", Shortcut::new(Key::Escape))
                } else {
                    (IconName::SidebarCollapsed, "展开目录", contents_shortcut())
                };
                let toggle = ui
                    .button("目录")
                    .icon(icon)
                    .icon_only()
                    .ghost()
                    .tooltip(format_args!("{action}　{key}"))
                    .response();
                if self.settings_view.visible() {
                    return;
                }
                if toggle.clicked() || ui.shortcut_pressed(contents_shortcut()) {
                    release_pointer_focus(ui);
                    self.show_toc = !self.show_toc;
                    if self.show_toc {
                        self.marks = None;
                        self.search = None;
                    }
                } else if (toggle.hovered() || toggle.focused())
                    && ui.input().keys.contains(&Key::Escape)
                {
                    // Escape also closes the drawer when its tooltip claims the key.
                    self.show_toc = false;
                }
            });
        });
        8.0 + theme.control_height + TOOLBAR_GAP
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, total: f32, start: f32, height: f32) {
        let focused = ui.window_focused();
        let inset = if self.settings.system_title_bar {
            6.0
        } else {
            3.0 * ui.theme().control_height + 14.0
        };
        let mut start = start;
        let step = ui.theme().control_height + TOOLBAR_GAP;
        if !self.show_toc && (self.library.is_some() || !self.is_sample_mode) {
            ui.row()
                .absolute()
                .left(INSET + start)
                .top(INSET)
                .h(height)
                .gap(TOOLBAR_GAP)
                .children(|ui| {
                    if self.library.is_some() {
                        if toolbar_button(ui, "返回书架", IconName::Home) {
                            self.show_shelf();
                            ui.set_title(self.window_title());
                            ui.waker().wake();
                        }
                        start += step;
                    }
                    if !self.has_book() {
                        if toolbar_button(ui, "打开书籍", IconName::FolderOpen) {
                            contents::choose_book(ui);
                        }
                        start += step;
                        return;
                    }
                    if toolbar_button(ui, "搜索本书", IconName::Search) {
                        self.open_find();
                    }
                    start += step;
                    if self.can_bookmark() {
                        if toolbar_button(ui, "书签", IconName::Bookmark) {
                            self.open_marks(false);
                        }
                        start += step;
                    }
                });
        }
        let missing = self
            .page_bitmap
            .as_ref()
            .is_some_and(|page| page.missing_glyphs());
        if missing {
            start += step;
        }
        let width = (total - start).max(0.);
        let available = (width - inset).max(0.0);
        let theme = ui.theme();
        // Limit damage to the moving text, leaving the rest of the draggable
        // header and window controls in place. Keep long titles ellipsized.
        let label_width = if self.is_sample_mode {
            520.0 * theme.text_scale
        } else {
            let font = Font::ui(theme.font_size);
            let fonts = ui.font_system();
            let title = &self.active_entry().book.metadata().title;
            let mut natural = fonts
                .measure(font.weight(FontWeight::SEMIBOLD), title)
                .ceil()
                + 16.0;
            if available >= 540. * theme.text_scale
                && self.chapter_title != *title
                && !self.chapter_title.is_empty()
            {
                natural += 20.0 + fonts.measure(font, &self.chapter_title).ceil();
            }
            natural.min(40.0 * theme.font_size)
        };
        let caption = available.min(label_width);
        let center = (total - caption) * 0.5;
        let left = center.clamp(start, start + (available - caption));
        ui.row()
            .absolute()
            .left(INSET + left)
            .top(INSET)
            .h(height)
            .gap(4)
            .w(caption)
            .overflow_hidden()
            .when(!focused, |row| row.opacity(0.7))
            .children(|ui| ui.key("book-title", |ui| self.book_title(ui, available)));
        if missing {
            let warning = Theme {
                foreground: ui.theme().accent,
                ..ui.theme()
            };
            ui.row()
                .absolute()
                .left(INSET + start - step)
                .top(INSET)
                .h(height)
                .children(|ui| {
                    ui.with_theme(warning, |ui| {
                        if icon_control(ui, "本页有缺字，选择后备字体", IconName::Warning).clicked()
                        {
                            ui.clear_focus();
                            self.settings_view.open_typography();
                        }
                    });
                });
        }
        if !self.settings.system_title_bar {
            ui.row()
                .absolute()
                .right(INSET + 6.0)
                .top(INSET)
                .h(height)
                .when(!focused, |row| row.opacity(0.7))
                .children(|ui| window_buttons(ui, "关闭"));
        }
    }

    fn book_title(&mut self, ui: &mut Ui<'_>, width: f32) {
        let scale = ui.theme().text_scale;
        let compact = width < 540.0 * scale;
        if self.is_sample_mode && width > 240.0 * scale {
            let mut index = self.active_book_idx;
            let changed = if compact {
                let choices: Vec<_> = self
                    .books
                    .iter()
                    .enumerate()
                    .map(|(i, book)| (i, book.label.as_str()))
                    .collect();
                ui.select(&mut index, &choices)
                    .small()
                    .aria_label("内置样本")
                    .changed()
            } else {
                ui.segmented(&mut index)
                    .small()
                    .aria_label("内置样本")
                    .children(|group| {
                        for (i, book) in self.books.iter().enumerate() {
                            group.item(i, &book.label);
                        }
                    })
            };
            if changed {
                release_pointer_focus(ui);
                self.switch_sample(index);
            }
        }
        if width >= 170.0 * scale && (!self.is_sample_mode || width >= 410.0 * scale) {
            ui.row().w_fill().px(8).gap(8).children(|ui| {
                let title = &self.active_entry().book.metadata().title;
                let chapter =
                    !compact && !self.chapter_title.is_empty() && self.chapter_title != *title;
                ui.text(title)
                    .font_semibold()
                    .truncate()
                    .when(!chapter, |label| label.w_fill());
                if chapter {
                    let line = ui.theme().border_strong;
                    ui.column().w(1).h(12).bg(line).children(|_| {});
                    ui.text(&self.chapter_title).muted().truncate();
                }
            });
        }
    }

    fn reading_page(
        &mut self,
        ui: &mut Ui<'_>,
        mode: ReadingMode,
        (left, top): (f32, f32),
        visible: f32,
        gear: Rect,
    ) {
        let pixels = self
            .page_bitmap
            .as_ref()
            .map_or(self.viewport_phys, |page| page.size());
        // The old page can outlive a DPI or zoom change. Its pixels still
        // occupy the same physical span at the new logical scale.
        let width = pixels.0 as f32 / self.scale_factor;
        let height = pixels.1 as f32 / self.scale_factor;
        let overlay = self.settings.toc_layout == TocLayout::Overlay;
        let cropped = left + width > ui.window_size().0 - 2.0 * INSET + 1.0;
        let (_, page) = ui
            .column()
            .fill()
            .overflow_hidden()
            .children_with_response(|ui| {
                ui.column()
                    .absolute()
                    .left(left)
                    .top(top)
                    .size(width, height)
                    .center()
                    .children(|ui| {
                        if self.failed_path.is_some() {
                            let retry = ui
                                .column()
                                .w_fill()
                                .px(24)
                                .items_center()
                                .gap(10)
                                .children(|ui| {
                                    ui.icon(IconName::FileOpen).size(28);
                                    ui.text("无法打开这本书").text_size(18).font_semibold();
                                    if let Some(error) = &self.status_error {
                                        ui.text(error).muted().line_clamp(2);
                                    }
                                    ui.row().gap(8).children(|ui| {
                                        let retry = ui.button("重试").outline().clicked();
                                        if ui.button("选择其他书籍").primary().clicked() {
                                            contents::choose_book(ui);
                                        }
                                        retry
                                    })
                                });
                            if retry && let Some(path) = self.failed_path.take() {
                                self.open_epub_file(&path);
                            }
                        } else if let Some(error) = &self.status_error {
                            ui.text(error).muted();
                        } else if self.page_bitmap.is_some() {
                            ui.custom_area(PAGE, width, height)
                                .revision(self.page_revision)
                                .pointer_events_none()
                                .aria_role(cpui::accesskit::Role::Image)
                                .aria_label("Sepia reading page");
                            if self.selection.is_some() {
                                let scale = self.scale_factor;
                                for r in &self.regions.highlights {
                                    ui.column()
                                        .absolute()
                                        .left(r.x / scale)
                                        .top(r.y / scale)
                                        .size(r.w / scale, r.h / scale)
                                        .rounded(2)
                                        .bg(Color::hex(0xe5aa25).alpha(0.38))
                                        .children(|_| {});
                                }
                            }
                        } else {
                            ui.text(if self.opening.is_some() {
                                "正在打开…"
                            } else {
                                "正在排版…"
                            })
                            .muted();
                        }
                    });
                let paper = ui.theme().surface;
                // Soften just the cut edge of a line while the old page is wider.
                let edge = ui.column().absolute().top(0).bottom(0).w(44);
                let edge = if overlay && visible > 0.0 {
                    edge.left(visible)
                        .bg_gradient(Gradient::linear(90.0, paper, paper.alpha(0.0)))
                } else if cropped {
                    edge.right(0)
                        .bg_gradient(Gradient::linear(90.0, paper.alpha(0.0), paper))
                } else {
                    edge
                };
                edge.children(|_| {});
            });
        let mut exposed = page.rect();
        exposed.x += visible;
        exposed.w -= visible;
        if self.note.is_some() || self.settings_view.visible() {
            return;
        }
        if let Some((x, y)) = ui.pointer()
            && exposed.contains(x, y)
            && page.hovered()
        {
            let px = (x - page.rect().x - left) * self.scale_factor;
            let py = (y - page.rect().y - top) * self.scale_factor;
            if let Some((_, target)) = self.regions.notes.iter().find(|(r, _)| r.contains(px, py)) {
                ui.set_cursor(cpui::CursorIcon::Pointer);
                if page.clicked() {
                    self.open_note(ui, target.clone());
                    return;
                }
            }
        }
        if page.clicked() && self.show_toc && overlay {
            self.show_toc = false;
        } else if page.clicked()
            && self.page_bitmap.is_some()
            && let Some((x, _)) = ui.pointer()
        {
            let split = if mode == ReadingMode::Spread {
                0.5
            } else {
                0.32
            };
            let previous = x < exposed.x + exposed.w * split;
            self.turn_page(if previous { -1 } else { 1 });
        }
        if mode == ReadingMode::Scroll && ui.input().scroll != 0.0 {
            // A finger drag has a pointer position but no hovered widget.
            let touch = ui.input().touch_scroll
                && ui
                    .pointer()
                    .is_some_and(|(x, y)| exposed.contains(x, y) && !gear.contains(x, y));
            if page.hovered() || touch {
                self.scroll_by(ui.input().scroll);
            }
        }
    }

    fn status_bar(
        &mut self,
        ui: &mut Ui<'_>,
        mode: ReadingMode,
        bar: Rect,
        opacity: f32,
        enabled: bool,
    ) {
        if !self.has_book() && !self.progress_error() {
            return;
        }
        let width = ui.window_size().0;
        let compact = width < 560.0 * ui.theme().text_scale;
        // A full-width row would join the drawer's damage at the bottom
        // corner and force a full-window repaint on its first and last frame.
        ui.row()
            .absolute()
            .left(bar.x)
            .top(bar.y)
            .h(bar.h)
            .max_w(bar.w)
            .pl(4)
            .gap(if compact { 4 } else { 9 })
            .opacity(opacity)
            .disabled(!enabled)
            .children(|ui| self.page_progress(ui, mode, compact));
        if !compact && !self.progress_error() {
            ui.row()
                .absolute()
                .right(width - bar.right())
                .top(bar.y)
                .h(bar.h)
                .opacity(opacity)
                .disabled(!enabled)
                .children(|ui| self.diagnostics(ui));
        }
    }

    fn page_progress(&mut self, ui: &mut Ui<'_>, mode: ReadingMode, compact: bool) {
        if self.progress_error() {
            let changed = self.restore_failed && self.library.is_some();
            let message = if changed {
                super::library::SOURCE_CHANGED
            } else if let Some(error) = self.close_error {
                error
            } else if self.restore_failed {
                "无法读取进度"
            } else {
                "阅读进度未保存"
            };
            ui.text(message).text_sm().muted().truncate();
            if ui
                .button(if changed { "重新打开" } else { "重试" })
                .small()
                .clicked()
            {
                if changed {
                    self.retry_progress();
                    ui.waker().wake();
                } else if self.close_error.is_some() {
                    ui.request_close();
                } else {
                    self.retry_progress();
                }
            }
            if self.close_error.is_some() && ui.button("仍然退出").small().ghost().clicked() {
                ui.close_window();
            }
            return;
        }
        if icon_button(ui, "上一页", IconName::ChevronLeft) {
            self.turn_page(-1);
        }
        let session = self.session.displayed_pagination(mode);
        if session.page_count == 0 {
            ui.text("排版中…").text_sm().muted();
        } else {
            if session.chunk_count > 1 && !compact {
                ui.text(format_args!(
                    "分片 {}/{}",
                    session.chunk_index + 1,
                    session.chunk_count
                ))
                .text_sm()
                .muted();
            }
            match session.mode {
                ReadingMode::Scroll => {
                    ui.text(format_args!("滚动 {:.1}%", session.fraction() * 100.0))
                }
                ReadingMode::Spread => ui.text(format_args!(
                    "双页 {} / {}",
                    session.page_index + 1,
                    session.page_count
                )),
                ReadingMode::Single => ui.text(format_args!(
                    "第 {} / {} 页",
                    session.page_index + 1,
                    session.page_count
                )),
            }
            .text_sm()
            .tabular_nums(true);
        }
        let next = icon_button(ui, "下一页", IconName::ChevronRight);
        let entry = self.active_entry();
        let total = entry.book.spine().len();
        if total > 1 && session.page_count > 0 {
            let progress = entry.progress(session.spine_index, session.chapter_fraction());
            let estimate = if entry.accuracy == Accuracy::Estimated {
                "约 "
            } else {
                ""
            };
            if !compact {
                ui.text(format_args!(
                    "第 {} / {} 章",
                    session.spine_index + 1,
                    total
                ))
                .text_sm()
                .muted();
            }
            if !compact && ui.window_size().0 > 680. * ui.theme().text_scale {
                let track = ui.theme().border_strong;
                let ink = ui.theme().accent;
                ui.canvas(96., 10.).pointer_events_none().paint(|p| {
                    p.rounded(Rect::new(0., 3.5, 96., 3.), 1.5, track);
                    let filled = progress * 0.96;
                    if filled > 0. {
                        p.rounded(Rect::new(0., 3.5, filled.max(2.), 3.), 1.5, ink);
                    }
                });
            }
            ui.text(format_args!("{estimate}{progress:.1}%"))
                .text_sm()
                .muted();
        }
        if next {
            self.turn_page(1);
        }
    }

    fn diagnostics(&self, ui: &mut Ui<'_>) {
        let layout = if self.last_layout_reused {
            "复用排版".to_string()
        } else {
            format!("排版 {:.1}ms", self.last_layout_us as f64 / 1000.0)
        };
        let render = if self.last_from_cache {
            "页缓存命中".to_string()
        } else {
            format!("光栅 {:.1}ms", self.last_render_us as f64 / 1000.0)
        };
        let search_bytes = self
            .search
            .as_ref()
            .map_or(0, crate::search::Search::approx_bytes);
        let dpi = self.scale_factor / ui.zoom() * 100.0;
        let muted = ui.theme().muted_foreground;
        ui.icon(IconName::Info).size(15).text_color(muted).tooltip(format_args!(
            "B{}:@{}  ·  DPI {:.0}%  ·  {}×{}\n{}  ·  {}\n字 {:.1} MB  ·  页 {:.1} MB  ·  图 {:.1} MB  ·  排 {:.1} MB  ·  搜 {:.1} MB",
            self.session.current_anchor.block_index,
            self.session.current_anchor.byte_offset,
            dpi,
            self.viewport_phys.0, self.viewport_phys.1, layout, render,
            self.last_stats.glyph_bytes as f64 / (1024.0 * 1024.0),
            self.last_stats.page_bytes as f64 / (1024.0 * 1024.0),
            self.last_stats.image_bytes as f64 / (1024.0 * 1024.0),
            self.last_layout_cache_bytes as f64 / (1024.0 * 1024.0),
            search_bytes as f64 / (1024.0 * 1024.0),
        ));
    }
}

// A whole excerpt is a single tab stop. Its visible text is allowed to
// wrap independently of the keyboard target and its focus outline.
fn drawer_action(ui: &mut Ui<'_>, label: &str, height: f32) -> bool {
    let response = ui.column().absolute().inset(0).children(|ui| {
        ui.canvas(cpui::Sizing::FILL, height)
            .keys(&[Key::Enter, Key::Space])
            .aria_role(cpui::accesskit::Role::Button)
            .aria_label(label)
            .rounded(6.)
            .paint(|_| {})
    });
    response.clicked()
        || ui.key_pressed_on(&response, Key::Enter)
        || ui.key_pressed_on(&response, Key::Space)
}

fn window_buttons(ui: &mut Ui<'_>, close_label: &str) {
    let theme = ui.theme();
    let controls = Theme {
        foreground: theme.muted_foreground,
        ..theme
    };
    ui.with_theme(controls, |ui| {
        ui.row().gap(2).children(|ui| {
            if window_button(ui, "最小化", IconName::Minus) {
                ui.minimize_window();
            }
            let maximized = ui.window_maximized();
            let (title, icon) = if maximized {
                ("还原", IconName::WindowRestore)
            } else {
                ("最大化", IconName::WindowMaximize)
            };
            if window_button(ui, title, icon) {
                ui.set_window_maximized(!maximized);
            }
            if close_button(ui, close_label) {
                ui.request_close();
            }
        })
    });
}

fn close_button(ui: &mut Ui<'_>, label: &str) -> bool {
    let theme = ui.theme();
    let side = theme.control_height;
    let button = ui
        .canvas(side, side)
        .rounded(theme.radius)
        .keys(&[Key::Space, Key::Enter])
        .aria_role(cpui::accesskit::Role::Button)
        .aria_label(label)
        .paint(|p| {
            let ink = if p.response().hovered() || p.response().pressed() {
                let fill = if p.response().pressed() {
                    theme.danger_active
                } else {
                    theme.danger
                };
                p.rounded(cpui::Rect::new(0.0, 0.0, side, side), theme.radius, fill);
                Color::hex(0xffffff)
            } else {
                theme.muted_foreground
            };
            let size = theme.font_size + 2.0;
            let start = (side - size) / 2.0;
            p.icon(
                IconName::Close,
                cpui::Rect::new(start, start, size, size),
                ink,
            );
        });
    ui.tooltip_with(&button, label)
        .delay(std::time::Duration::from_millis(500));
    button.clicked()
        || ui.key_pressed_on(&button, Key::Enter)
        || ui.key_pressed_on(&button, Key::Space)
}

fn icon_control<'u, 'a>(
    ui: &'u mut Ui<'a>,
    label: &str,
    icon: IconName,
) -> Element<'u, 'a, Button> {
    let tip = match icon {
        IconName::ChevronLeft => "上一页　←",
        IconName::ChevronRight => "下一页　→",
        _ => label,
    };
    ui.button(label).icon(icon).icon_only().tooltip(tip).ghost()
}

fn toolbar_icons(theme: Theme) -> Theme {
    // CPUI sizes button icons two logical pixels above the font size.
    // A 16px icon stays on whole pixel sizes at quarter-step display scales.
    Theme {
        font_size: theme.text_size(14),
        foreground: theme.muted_foreground,
        ..theme
    }
}

fn toolbar_button(ui: &mut Ui<'_>, label: &str, icon: IconName) -> bool {
    let clicked = ui.with_theme(toolbar_icons(ui.theme()), |ui| {
        icon_control(ui, label, icon).clicked()
    });
    if clicked {
        release_pointer_focus(ui);
    }
    clicked
}

fn window_button(ui: &mut Ui<'_>, label: &str, icon: IconName) -> bool {
    let maximize = matches!(icon, IconName::WindowMaximize | IconName::WindowRestore);
    let clicked = icon_control(ui, label, icon)
        .when(maximize, |button| button.maximize_button())
        .clicked();
    if clicked {
        release_pointer_focus(ui);
    }
    clicked
}

fn icon_button(ui: &mut Ui<'_>, label: &str, icon: IconName) -> bool {
    let clicked = icon_control(ui, label, icon).small().clicked();
    if clicked {
        release_pointer_focus(ui);
    }
    clicked
}

fn apply_theme(ui: &mut Ui<'_>, kind: ThemeKind, motion: bool) {
    let theme = reader_theme(kind, motion);
    // CPUI's palette fade loses text contrast between light and dark.
    // Swap the palette immediately and keep motion for controls and scrolling.
    if theme.motion > 0.0 && ui.theme().surface != theme.surface {
        ui.set_theme(Theme {
            motion: 0.0,
            ..theme
        });
    }
    ui.set_theme(theme);
}

pub(super) fn reader_theme(kind: ThemeKind, motion: bool) -> Theme {
    let palette = kind.palette();
    let base = if kind == ThemeKind::Night {
        Theme::dark()
    } else {
        Theme::light()
    };
    let dark = base.is_dark();
    let ink = Color::hex(if dark { 0xffffff } else { 0x000000 });
    let (foreground, muted_foreground) = if kind == ThemeKind::Sepia {
        (Color::hex(0x2a2824), Color::hex(0x5f5a52))
    } else {
        (rgba_to_color(palette.fg), rgba_to_color(palette.muted))
    };
    let surface = rgba_to_color(palette.bg);
    let panel = rgba_to_color(palette.panel);
    Theme {
        background: rgba_to_color(palette.bar),
        foreground,
        surface,
        muted_foreground,
        border: ink.alpha(if dark { 0.06 } else { 0.07 }),
        border_strong: panel.mix(ink, if dark { 0.16 } else { 0.14 }),
        muted: surface.mix(ink, if dark { 0.12 } else { 0.07 }),
        secondary: panel,
        secondary_foreground: foreground,
        danger: if dark {
            base.danger
        } else {
            Color::hex(0xbb3434)
        },
        motion: if motion { base.motion } else { 0.0 },
        font_size: 13.0,
        font_size_sm: 12.0,
        control_height: 28.0,
        control_height_sm: 24.0,
        radius: 6.0,
        radius_sm: 6.0,
        radius_lg: 10.0,
        ..base
    }
    .with_accent(rgba_to_color(palette.accent))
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
        fit_initial_window(ui, DEFAULT_SIZE);
    }
}
