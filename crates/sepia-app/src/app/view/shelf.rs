mod card;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use cpui::{
    Align, Bitmap, ButtonVariant, FileDialog, FillRule, IconName, Key, Path, Rect, Response,
    Scrollbar, Shortcut, Theme, Ui,
};
use crossbeam_channel::Receiver;
use sepia_storage::{LibraryId, ShelfBook};

use super::{SepiaApp, window_buttons};
use crate::app::{
    library::{Client, ImportOutcome},
    window::app_icon,
};

use card::{BookAction, CARD_PAD};

const TITLE_HEIGHT: f32 = 52.0;

const SORTS: [&str; 3] = ["最近阅读", "按书名", "按作者"];
const MAX_CACHED_COVERS: usize = 64;

enum PendingUpdate {
    Load(Receiver<Vec<ShelfBook>>),
    Remove(Receiver<Vec<ShelfBook>>),
    Import(Receiver<ImportOutcome>),
}

enum UpdateEffect {
    None,
    Removed,
    Imported { imported: usize, failed: usize },
}

impl PendingUpdate {
    fn try_recv(&self) -> Option<(Vec<ShelfBook>, UpdateEffect)> {
        match self {
            Self::Load(rx) => rx.try_recv().ok().map(|books| (books, UpdateEffect::None)),
            Self::Remove(rx) => rx
                .try_recv()
                .ok()
                .map(|books| (books, UpdateEffect::Removed)),
            Self::Import(rx) => rx.try_recv().ok().map(|outcome| {
                (
                    outcome.books,
                    UpdateEffect::Imported {
                        imported: outcome.imported,
                        failed: outcome.failed,
                    },
                )
            }),
        }
    }
}

#[derive(Default)]
pub(crate) struct ShelfCache {
    books: Vec<ShelfBook>,
    covers: HashMap<LibraryId, (Option<Bitmap>, u64)>,
    cover_tick: u64,
}

#[derive(Default)]
pub(crate) struct Shelf {
    books: Vec<ShelfBook>,
    updates: VecDeque<PendingUpdate>,
    query: String,
    sort: usize,
    filtered: Vec<usize>,
    covers: HashMap<LibraryId, (Option<Bitmap>, u64)>,
    cover_tick: u64,
    visible_since: u64,
    pending: HashMap<LibraryId, Receiver<Option<Bitmap>>>,
}

impl Shelf {
    pub(in crate::app) fn from_cache(cache: ShelfCache) -> Self {
        let mut shelf = Self {
            books: cache.books,
            covers: cache.covers,
            cover_tick: cache.cover_tick,
            ..Default::default()
        };
        shelf.filter();
        shelf
    }

    pub(in crate::app) fn into_cache(mut self) -> ShelfCache {
        // Returning to the shelf should paint the last screen immediately.
        // Older thumbnails can be read from the library when scrolled back in.
        self.covers
            .retain(|_, (_, tick)| *tick > self.visible_since);
        for (id, rx) in self.pending.drain() {
            if let Ok(cover) = rx.try_recv() {
                self.cover_tick += 1;
                self.covers.insert(id, (cover, self.cover_tick));
            }
        }
        ShelfCache {
            books: self.books,
            covers: self.covers,
            cover_tick: self.cover_tick,
        }
    }

    #[cfg(test)]
    pub(in crate::app) fn cached_cover_count(&self) -> usize {
        self.covers.len()
    }

    #[cfg(test)]
    pub(in crate::app) fn pending_cover_count(&self) -> usize {
        self.pending.len()
    }

    pub(in crate::app) fn refresh(&mut self, client: &Client, remove: Option<LibraryId>) {
        let rx = client.shelf(remove);
        self.updates.push_back(if remove.is_some() {
            PendingUpdate::Remove(rx)
        } else {
            PendingUpdate::Load(rx)
        });
    }

    pub(super) fn track_import(&mut self, update: Receiver<ImportOutcome>) {
        self.updates.push_back(PendingUpdate::Import(update));
    }

    fn filter(&mut self) {
        let query = self.query.trim().to_lowercase();
        self.filtered = self
            .books
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                (query.is_empty()
                    || b.title.to_lowercase().contains(&query)
                    || b.authors.to_lowercase().contains(&query))
                .then_some(i)
            })
            .collect();
        if self.sort != 0 {
            self.filtered.sort_by_cached_key(|&i| {
                let b = &self.books[i];
                if self.sort == 1 {
                    b.title.to_lowercase()
                } else {
                    b.authors.to_lowercase()
                }
            });
        }
    }

    fn poll(&mut self, ui: &mut Ui<'_>) {
        while let Some((books, effect)) = self.updates.front().and_then(PendingUpdate::try_recv) {
            self.updates.pop_front();
            self.books = books;
            if self.books.is_empty()
                || matches!(effect, UpdateEffect::Imported { imported, .. } if imported > 0)
            {
                self.query.clear();
            }
            self.filter();
            match effect {
                UpdateEffect::None => {}
                UpdateEffect::Removed => {
                    ui.toast("已从书架移除");
                }
                UpdateEffect::Imported { imported, failed } => {
                    if failed > 0 {
                        let message = if imported > 0 {
                            format!("已导入 {imported} 本，另有 {failed} 本导入失败")
                        } else if failed == 1 {
                            "无法导入这本书，请检查文件位置或格式".to_owned()
                        } else {
                            "无法导入所选书籍，请检查文件位置或格式".to_owned()
                        };
                        ui.toast(message).warning();
                    }
                }
            }
        }
        self.pending.retain(|&id, rx| {
            if let Ok(cover) = rx.try_recv() {
                self.cover_tick += 1;
                self.covers.insert(id, (cover, self.cover_tick));
                false
            } else {
                true
            }
        });
    }

    fn title_bar(&mut self, ui: &mut Ui<'_>, system: bool, modal: bool) {
        let theme = ui.theme();
        let width = ui.window_size().0;
        // Below 480 logical pixels the gear and window buttons need more
        // space than the brand. Reserve their actual footprint before search.
        let compact = width < 480.;
        let controls = if system {
            0.
        } else {
            3. * theme.control_height + 10.
        };
        let search_width = if compact {
            width - 48. - controls - 60.
        } else {
            (width - 2. * (controls + 54.)).min(340.)
        };
        ui.row()
            .w_fill()
            .h(TITLE_HEIGHT.max(theme.control_height + 14.0))
            .px(10)
            .when(!system, |row| row.drag_window())
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .when(compact && !self.books.is_empty(), |row| row.w(48.))
                    .pl(if width >= 690.0 { 20 } else { 4 })
                    .gap(8)
                    .children(|ui| {
                        ui.image(app_icon()).size(24, 24);
                        if !compact || self.books.is_empty() {
                            ui.text("Sepia").text_size(17).font_semibold();
                        }
                    });
                if !self.books.is_empty() {
                    self.search(ui, search_width, modal);
                }
                ui.row().w_fill().justify_end().children(|ui| {
                    if !system {
                        window_buttons(ui, "关闭");
                    }
                });
            });
    }

    fn search(&mut self, ui: &mut Ui<'_>, width: f32, modal: bool) {
        let theme = ui.theme();
        let shortcut = Shortcut::command('k');
        let focus = !modal
            && (ui.shortcut_pressed(shortcut) || ui.shortcut_pressed(Shortcut::command('f')));
        let clear = !modal && ui.key_pressed(Key::Escape) && !self.query.is_empty();
        if clear {
            self.query.clear();
        }
        let (input, bar) = ui
            .row()
            .w(width)
            .h(theme.control_height + 4.0)
            .px(10)
            .gap(4)
            .bg(theme.secondary)
            .rounded(10)
            .border(1, theme.border)
            .focus_within(|s| s.border(1, theme.accent))
            .children_with_response(|ui| {
                let input = ui
                    .text_input(&mut self.query)
                    .unframed()
                    .w_fill()
                    .icon(IconName::Search)
                    .placeholder(if width < 210.0 {
                        "搜索书架"
                    } else {
                        "搜索书名或作者"
                    })
                    .aria_label("搜索书架")
                    .clearable()
                    .max_length(128)
                    .response();
                if width >= 240.0 && self.query.is_empty() && !input.focused() {
                    ui.kbd(shortcut);
                }
                input
            });
        if focus || bar.clicked() {
            ui.focus(&input);
        }
        if clear || input.changed() {
            self.filter();
        }
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, pad: f32, failed: bool) {
        let compact = ui.window_size().0 < 470.0 * ui.theme().text_scale;
        ui.row()
            .w_fill()
            .px(pad)
            .h(if compact { 56 } else { 78 })
            .gap(12)
            .children(|ui| {
                ui.text("书架")
                    .text_size(if compact { 19 } else { 26 })
                    .font_semibold();
                if !self.books.is_empty() {
                    let total = self.books.len();
                    ui.row().pt(6).children(|ui| {
                        if self.query.trim().is_empty() {
                            ui.text(format_args!("{total} 本")).text_sm().muted();
                        } else {
                            ui.text(format_args!("{} / {total} 本", self.filtered.len()))
                                .text_sm()
                                .muted();
                        }
                    });
                }
                ui.spacer();
                if !self.books.is_empty() {
                    self.sort_menu(ui, compact);
                }
                let label = if failed {
                    "打开书籍"
                } else {
                    "导入书籍"
                };
                let button = if compact {
                    compact_button(
                        ui,
                        label,
                        IconName::FolderOpen,
                        ButtonVariant::Primary,
                        None,
                    )
                } else {
                    ui.button(label)
                        .primary()
                        .icon(if failed {
                            IconName::FolderOpen
                        } else {
                            IconName::Plus
                        })
                        .response()
                };
                if button.clicked() {
                    if failed {
                        super::contents::choose_book(ui);
                    } else {
                        import_books(ui);
                    }
                }
            });
    }

    fn sort_menu(&mut self, ui: &mut Ui<'_>, compact: bool) {
        let selected = SORTS[self.sort];
        let trigger = if compact {
            compact_button(
                ui,
                "书架排序",
                IconName::Sort,
                ButtonVariant::Ghost,
                Some(selected),
            )
        } else {
            ui.button(selected)
                .ghost()
                .icon_end(IconName::ChevronDown)
                .aria_label("书架排序")
                .aria_description(selected)
                .response()
        };
        let chosen = ui.dropdown_menu(&trigger).align(Align::End).children(|ui| {
            let mut next = self.sort;
            for (index, name) in SORTS.iter().enumerate() {
                if ui
                    .menu_item(name)
                    .when(index == self.sort, |item| {
                        item.icon(IconName::Check).aria_description("当前排序")
                    })
                    .clicked()
                {
                    next = index;
                }
            }
            next
        });
        if let Some(sort) = chosen
            && sort != self.sort
        {
            self.sort = sort;
            self.filter();
        }
    }

    fn grid(&mut self, ui: &mut Ui<'_>, client: &Client, width: f32) -> Option<(PathBuf, bool)> {
        // Reserve the scrollbar gutter even when the last row fits.
        let available = width - 12.0;
        let layout = card::Layout::for_window(ui, available);
        let cols = (((available + 8.0) / (layout.width + 8.0)).floor() as usize).max(1);
        let gap = ((available - layout.width * cols as f32) / cols.saturating_sub(1).max(1) as f32)
            .max(0.0);
        self.visible_since = self.cover_tick;
        let mut visible = HashSet::new();
        let mut open = None;
        let mut remove = None;
        ui.key(
            (self.query.as_str(), self.sort, cols, layout.compact),
            |ui| {
                ui.list(self.filtered.len().div_ceil(cols))
                    .row_height(layout.row_height)
                    .fill()
                    .scrollbar(Scrollbar::Auto)
                    .scrollbar_gutter()
                    .show(|ui, row| {
                        ui.row()
                            .w_fill()
                            .h(layout.row_height)
                            .gap(gap)
                            .items_start()
                            .children(|ui| {
                                for &i in self.filtered.iter().skip(row * cols).take(cols) {
                                    let book = &self.books[i];
                                    visible.insert(book.id);
                                    if self.pending.len() < 3
                                        && !self.pending.contains_key(&book.id)
                                        && !self.covers.contains_key(&book.id)
                                    {
                                        self.pending.insert(book.id, client.cover(book));
                                    }
                                    let cover =
                                        if let Some((bmp, used)) = self.covers.get_mut(&book.id) {
                                            self.cover_tick += 1;
                                            *used = self.cover_tick;
                                            bmp.as_ref()
                                        } else {
                                            None
                                        };
                                    let action =
                                        ui.key(book.id, |ui| layout.book_card(ui, book, cover));
                                    match action {
                                        Some(BookAction::Open) => {
                                            open = Some((PathBuf::from(&book.path), false))
                                        }
                                        Some(BookAction::OpenNewWindow) => {
                                            open = Some((PathBuf::from(&book.path), true))
                                        }
                                        Some(BookAction::Remove) => remove = Some(book.id),
                                        None => {}
                                    }
                                }
                            });
                    });
            },
        );
        if self.covers.len() > MAX_CACHED_COVERS {
            let mut evictable: Vec<(u64, LibraryId)> = self
                .covers
                .iter()
                .filter(|(id, _)| !visible.contains(id))
                .map(|(&id, &(_, used))| (used, id))
                .collect();
            evictable.sort_unstable_by_key(|&(used, _)| used);
            let to_drop = self.covers.len().saturating_sub(MAX_CACHED_COVERS);
            for (_, id) in evictable.into_iter().take(to_drop) {
                self.covers.remove(&id);
            }
        }
        if let Some(id) = remove {
            self.covers.remove(&id);
            self.refresh(client, Some(id));
            return None;
        }
        open
    }
}

fn compact_button(
    ui: &mut Ui<'_>,
    label: &str,
    icon: IconName,
    variant: ButtonVariant,
    description: Option<&str>,
) -> Response {
    // CPUI's icon_only requires a tooltip. Use a regular square button with
    // an accessible name and no spacing between the icon and the empty text.
    let theme = Theme {
        spacing: 0.0,
        ..ui.theme()
    };
    ui.with_theme(theme, |ui| {
        ui.button("")
            .w(theme.control_height)
            .icon(icon)
            .variant(variant)
            .aria_label(label)
            .when_some(description, |button, text| button.aria_description(text))
            .response()
    })
}

pub(super) fn import_books(ui: &mut Ui<'_>) {
    ui.show_file_dialog(
        "import-epub",
        FileDialog::open_files()
            .title("导入书籍")
            .filter("EPUB 电子书", &["epub"]),
    );
}

fn empty(ui: &mut Ui<'_>) {
    let small = ui.window_size().1 < 390.;
    let theme = ui.theme();
    ui.column()
        .fill()
        .center()
        .gap(if small { 10 } else { 18 })
        .children(|ui| {
            ui.canvas(150, if small { 64 } else { 106 }).paint(|p| {
                let (w, h) = p.size();
                let s = h / 106.;
                let x = w / 2.;
                let ink = theme.accent;
                let paper = theme.surface;
                // Open leaves and a folded bookmark. All coordinates are mirrored
                // about the binding so the motif stays centered at any zoom.
                for side in [-1., 1.] {
                    let mid = x + side * 23. * s;
                    for page in [0., 1., 2.] {
                        let edge = x + side * (61. - page * 5.) * s;
                        let y = (30. - page * 8.) * s;
                        let mut leaf = Path::new();
                        leaf.move_to(x, 29. * s)
                            .cubic_to(mid, y - 8. * s, edge, y, edge, y)
                            .line_to(edge, y + 64. * s)
                            .cubic_to(mid, y + 64. * s, mid, 79. * s, x, 94. * s)
                            .close();
                        let color = match page as u8 {
                            0 => ink,
                            1 => paper.mix(ink, 0.3),
                            _ => paper,
                        };
                        p.fill_path(&leaf, FillRule::NonZero, color);
                        p.stroke_path(&leaf, cpui::StrokeStyle::new(1.5 * s), ink);
                    }
                    for y in [39., 46., 53.] {
                        let mut line = Path::new();
                        line.move_to(x + side * 10. * s, y * s).cubic_to(
                            mid,
                            (y - 6.) * s,
                            mid,
                            (y - 6.) * s,
                            x + side * 40. * s,
                            (y - 7.) * s,
                        );
                        p.stroke_path(&line, cpui::StrokeStyle::new(1.5 * s), ink.alpha(0.42));
                    }
                }
                let mut ribbon = Path::new();
                ribbon
                    .move_to(x + 13. * s, 19. * s)
                    .line_to(x + 24. * s, 15. * s)
                    .line_to(x + 24. * s, 49. * s)
                    .line_to(x + 18. * s, 44. * s)
                    .line_to(x + 13. * s, 52. * s)
                    .close();
                p.fill_path(&ribbon, FillRule::NonZero, ink);
            });
            ui.text("将 EPUB 拖到这里")
                .text_size(if small { 19 } else { 24 })
                .font_semibold();
            if ui
                .button("导入书籍")
                .primary()
                .icon(IconName::Plus)
                .clicked()
            {
                import_books(ui);
            }
        });
}

impl SepiaApp {
    pub(in crate::app) fn show_shelf(&mut self) {
        if let Some(client) = &self.library {
            self.opening = None;
            self.failed_path = None;
            let cache = if let Some(existing) = self.shelf.take() {
                existing.into_cache()
            } else {
                std::mem::take(&mut self.shelf_cache)
            };
            let mut shelf = Shelf::from_cache(cache);
            shelf.refresh(client, None);
            self.shelf = Some(shelf);
            self.search = None;
            self.marks = None;
            self.show_toc = false;
            self.note = None;
            self.selection = None;
            self.cover.reset();
            self.set_toc_sliding(false);
            self.finish_shelf_return();
        }
    }

    pub(in crate::app) fn finish_shelf_return(&mut self) {
        self.clear_page(None);
        // Navigation can still be waiting for a chapter boundary. Resolve it
        // without painting the result on the shelf or losing its saved position.
        if self.navigation_in_flight() {
            if self.session.dirty {
                self.dispatch_render();
            }
        } else {
            self.release_reader();
        }
    }

    pub(in crate::app) fn release_reader(&mut self) {
        if !self.has_book() {
            return;
        }
        self.session.next_request();
        self.restore_failed = false;
        self.clear_page(None);
        self.books = vec![crate::app::BookEntry::empty()];
        self.active_book_idx = 0;
        self.session.open(self.books[0].book.as_ref());
        self.chapter_title.clear();
        self.last_layout_cache_bytes = 0;
        self.last_stats = Default::default();
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(crate::worker::WorkerCommand::ReleaseForShelf);
        }
    }

    pub(super) fn shelf_window(&mut self, ui: &mut Ui<'_>) {
        let Some(shelf) = &mut self.shelf else { return };
        let Some(client) = &self.library else { return };
        shelf.poll(ui);
        let width = ui.window_size().0;
        let pad = if width < 620.0 { 18.0 } else { 36.0 };
        let theme = ui.theme();
        let mut open = None;
        let failed = client.failed();
        ui.column().fill().bg_surface().children(|ui| {
            shelf.title_bar(
                ui,
                self.settings.system_title_bar,
                self.settings_view.visible(),
            );
            ui.separator();
            ui.column().fill().overflow_hidden().children(|ui| {
                if !shelf.books.is_empty() || failed {
                    shelf.toolbar(ui, pad, failed);
                }
                if failed || self.close_error.is_some() {
                    ui.row().w_fill().px(pad).gap(8).children(|ui| {
                        ui.text(self.close_error.unwrap_or("书库读写失败")).muted();
                        if ui.button("重试").small().clicked() {
                            if self.close_error.is_some() {
                                ui.request_close();
                            } else {
                                client.retry();
                            }
                        }
                        if self.close_error.is_some()
                            && ui.button("仍然退出").small().ghost().clicked()
                        {
                            ui.close_window();
                        }
                    });
                }
                if shelf.books.is_empty() {
                    if !failed && shelf.updates.is_empty() {
                        empty(ui);
                    } else if !failed {
                        let label = if shelf
                            .updates
                            .iter()
                            .any(|update| matches!(update, PendingUpdate::Import(_)))
                        {
                            "正在导入书籍…"
                        } else {
                            "正在读取书架…"
                        };
                        ui.column().fill().center().children(|ui| {
                            ui.text(label).muted();
                        });
                    }
                } else if shelf.filtered.is_empty() {
                    ui.column().fill().center().children(|ui| {
                        ui.text("没有匹配的书籍").muted();
                    });
                } else {
                    let gutter = pad - CARD_PAD;
                    ui.column().fill().px(gutter).children(|ui| {
                        open = shelf.grid(ui, client, width - 2.0 * gutter);
                    });
                }
            });
        });
        let controls = if self.settings.system_title_bar {
            0.
        } else {
            3. * theme.control_height + 10.
        };
        let gear_top = (TITLE_HEIGHT.max(theme.control_height + 14.) - 28.) * 0.5;
        self.settings_button(ui, Rect::new(width - controls - 42., gear_top, 28., 28.));
        let open_requested = open.is_some();
        if let Some((path, new_window)) = open {
            if new_window {
                self.open_in_new_window(Some(&path));
            } else {
                self.open_epub_file(&path);
            }
        }
        if self.shelf.is_none() || self.notice.is_some() || open_requested {
            ui.waker().wake();
        }
        ui.set_title(self.window_title());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sepia_core::BookMetadata;
    use sepia_storage::{Library, Probe};

    #[test]
    fn sorting_and_filtering_never_lose_recent_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = Library::open(dir.path()).unwrap();
        for (title, author) in [
            ("A very long title repeated ".repeat(16), "Zulu"),
            ("B".to_string(), "Alpha"),
        ] {
            let path = dir.path().join(author);
            std::fs::write(&path, author).unwrap();
            let file = Probe::open(&path).unwrap().verify().unwrap();
            library
                .register(
                    &file,
                    &BookMetadata {
                        title,
                        authors: vec![author.into()],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let mut shelf = Shelf {
            books: library.shelf().unwrap(),
            ..Default::default()
        };
        for (sort, expected) in [(1, [1, 0]), (2, [0, 1]), (0, [0, 1])] {
            shelf.sort = sort;
            shelf.filter();
            assert_eq!(shelf.filtered, expected);
        }
        shelf.query = " zULu ".to_string();
        shelf.filter();
        assert_eq!(shelf.filtered, [1]);
    }
}
