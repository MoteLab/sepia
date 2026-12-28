mod card;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use cpui::{
    Align, Bitmap, ButtonVariant, Color, FileDialog, FillRule, IconName, Key, Painter, Path, Rect,
    Response, Scrollbar, Shortcut, Theme, Ui,
};
use crossbeam_channel::Receiver;
use sepia_storage::{LibraryId, ShelfBook};

use super::{INSET, STATUSBAR_H, SepiaApp, TOOLBAR_H, window_buttons};
use crate::app::{
    library::{Client, ImportOutcome},
    window::app_icon,
};

use card::{BookAction, CARD_PAD};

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
        let side = (3.0 * theme.control_height + 12.0).max(96.0);
        let search_width = (width - 2.0 * (side + 10.0)).clamp(100.0, 360.0);
        ui.row()
            .w_fill()
            .h(TOOLBAR_H.max(theme.control_height + 10.0))
            .px(10)
            .when(!system, |row| row.drag_window())
            .children(|ui| {
                ui.row().w_fill().pl(4).gap(7).children(|ui| {
                    ui.image(app_icon()).size(18, 18);
                    if width >= 390.0 {
                        ui.text("Sepia").font_semibold();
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
            .h(theme.control_height)
            .px(7)
            .gap(4)
            .bg_surface()
            .rounded_md()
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
        ui.row().w_fill().px(pad).h(60).gap(10).children(|ui| {
            ui.text("我的书架")
                .text_size(if compact { 17 } else { 20 })
                .font_semibold();
            if !self.books.is_empty() {
                let total = self.books.len();
                let group = ui.theme().secondary;
                ui.row().px(7).py(1).rounded(9).bg(group).children(|ui| {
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
                    ButtonVariant::Outline,
                    None,
                )
            } else {
                ui.button(label)
                    .outline()
                    .icon(IconName::FolderOpen)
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
        let layout = card::Layout::for_window(ui);
        let cols = ((available / (layout.width + 8.0)).floor() as usize).max(1);
        let gap = (available / cols as f32 - layout.width).max(0.0);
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
    let t = ui.theme();
    ui.column().fill().center().gap(14).children(|ui| {
        ui.canvas(122, 80).paint(|p| paint_empty_shelf(p, t));
        ui.text("导入第一本书").text_size(21).font_semibold();
        ui.text("将 EPUB 拖到这里，或从本地选择文件").muted();
        if ui
            .button("导入书籍")
            .primary()
            .icon(IconName::FolderOpen)
            .clicked()
        {
            import_books(ui);
        }
    });
}

struct BookTransform {
    ox: f32,
    oy: f32,
    sin: f32,
    cos: f32,
}

impl BookTransform {
    fn pt(&self, u: f32, v: f32) -> (f32, f32) {
        (
            self.ox + u * self.cos - v * self.sin,
            self.oy - u * self.sin - v * self.cos,
        )
    }

    fn rect(&self, u0: f32, v0: f32, u1: f32, v1: f32) -> Path {
        let mut path = Path::new();
        let [a, b, c, d] = [
            self.pt(u0, v0),
            self.pt(u1, v0),
            self.pt(u1, v1),
            self.pt(u0, v1),
        ];
        path.move_to(a.0, a.1)
            .line_to(b.0, b.1)
            .line_to(c.0, c.1)
            .line_to(d.0, d.1)
            .close();
        path
    }

    fn rounded_rect(&self, u0: f32, v0: f32, w: f32, h: f32, r: f32) -> Path {
        let r = r.min(w * 0.5).min(h * 0.5);
        let k = r * 0.552_284_8;
        let (u1, v1) = (u0 + w, v0 + h);
        let mut path = Path::new();
        let p = self.pt(u0 + r, v0);
        path.move_to(p.0, p.1);
        let p = self.pt(u1 - r, v0);
        path.line_to(p.0, p.1);
        let (c1, c2, end) = (
            self.pt(u1 - r + k, v0),
            self.pt(u1, v0 + r - k),
            self.pt(u1, v0 + r),
        );
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
        let p = self.pt(u1, v1 - r);
        path.line_to(p.0, p.1);
        let (c1, c2, end) = (
            self.pt(u1, v1 - r + k),
            self.pt(u1 - r + k, v1),
            self.pt(u1 - r, v1),
        );
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
        let p = self.pt(u0 + r, v1);
        path.line_to(p.0, p.1);
        let (c1, c2, end) = (
            self.pt(u0 + r - k, v1),
            self.pt(u0, v1 - r + k),
            self.pt(u0, v1 - r),
        );
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
        let p = self.pt(u0, v0 + r);
        path.line_to(p.0, p.1);
        let (c1, c2, end) = (
            self.pt(u0, v0 + r - k),
            self.pt(u0 + r - k, v0),
            self.pt(u0 + r, v0),
        );
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
        path.close();
        path
    }
}

struct BookSpine {
    ox: f32,
    w: f32,
    h: f32,
    angle_deg: f32,
    color: u32,
    title_plate: bool,
}

impl BookSpine {
    fn paint(&self, p: &mut Painter<'_>, shelf_y: f32) {
        let r = 2.5;
        let (sin, cos) = self.angle_deg.to_radians().sin_cos();
        // Place the tangent of the bottom-left rounded corner flush on the shelf.
        let xf = BookTransform {
            ox: self.ox,
            oy: shelf_y + r * (sin + cos - 1.0),
            sin,
            cos,
        };
        let body = xf.rounded_rect(0.0, 0.0, self.w, self.h, r);
        p.fill_path(&body, FillRule::NonZero, Color::hex(self.color));

        // Subtle spine sheen along the left edge without touching the corner arcs.
        let highlight = xf.rect(1.6, 3.5, 2.6, self.h - 3.5);
        p.fill_path(
            &highlight,
            FillRule::NonZero,
            Color::hex(0xffffff).alpha(0.10),
        );

        let foil = Color::hex(0xffefcb);
        for v in [7.5, 10.5] {
            let band = xf.rect(3.4, v, self.w - 3.4, v + 1.2);
            p.fill_path(&band, FillRule::NonZero, foil.alpha(0.86));
        }
        if self.title_plate {
            let plate = xf.rounded_rect(3.6, self.h - 15.5, self.w - 7.2, 4.8, 1.0);
            p.fill_path(&plate, FillRule::NonZero, foil.alpha(0.82));
        } else {
            let top_band = xf.rect(3.4, self.h - 8.5, self.w - 3.4, self.h - 7.3);
            p.fill_path(&top_band, FillRule::NonZero, foil.alpha(0.75));
        }
    }
}

fn paint_empty_shelf(p: &mut Painter<'_>, theme: Theme) {
    let shelf_y = 68.0;
    let books = [
        BookSpine {
            ox: 17.3,
            w: 17.0,
            h: 52.0,
            angle_deg: 0.0,
            color: 0x52645b,
            title_plate: false,
        },
        BookSpine {
            ox: 36.8,
            w: 19.0,
            h: 60.0,
            angle_deg: 0.0,
            color: 0x976248,
            title_plate: true,
        },
        BookSpine {
            ox: 58.3,
            w: 15.5,
            h: 46.0,
            angle_deg: 0.0,
            color: 0x52647c,
            title_plate: false,
        },
        BookSpine {
            ox: 90.6,
            w: 15.0,
            h: 52.0,
            angle_deg: 19.0,
            color: 0xb68b56,
            title_plate: false,
        },
    ];
    for book in &books {
        book.paint(p, shelf_y);
    }
    let plank = theme
        .foreground
        .mix(theme.surface, if theme.is_dark() { 0.45 } else { 0.25 });
    let shadow = Color::hex(0x000000).alpha(if theme.is_dark() { 0.28 } else { 0.08 });
    p.rounded(Rect::new(12.0, shelf_y + 3.0, 98.0, 2.0), 1.0, shadow);
    p.rounded(Rect::new(6.0, shelf_y, 110.0, 3.0), 1.5, plank);
}

impl SepiaApp {
    pub(in crate::app) fn show_shelf(&mut self) {
        if let Some(client) = &self.library {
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
            self.set_toc_sliding(false);
            self.clear_page(None);
            self.last_layout_cache_bytes = 0;
            if let Some(tx) = &self.worker_tx {
                let _ = tx.send(crate::worker::WorkerCommand::ReleaseForShelf);
            }
        }
    }

    pub(super) fn shelf_window(&mut self, ui: &mut Ui<'_>) {
        let Some(shelf) = &mut self.shelf else { return };
        let Some(client) = &self.library else { return };
        shelf.poll(ui);
        let (width, height) = ui.window_size();
        let pad = if width < 620.0 { 16.0 } else { 24.0 };
        let theme = ui.theme();
        let footer_h = STATUSBAR_H.max(theme.control_height_sm + 2.0);
        let mut open = None;
        let failed = client.failed();
        ui.column().fill().bg(theme.background).children(|ui| {
            shelf.title_bar(
                ui,
                self.settings.system_title_bar,
                self.settings_view.visible(),
            );
            ui.column().fill().px(INSET).children(|ui| {
                ui.column()
                    .fill()
                    .bg_surface()
                    .rounded_lg()
                    .overflow_hidden()
                    .children(|ui| {
                        if !shelf.books.is_empty() || failed {
                            shelf.toolbar(ui, pad, failed);
                        }
                        if failed {
                            ui.row().w_fill().px(pad).gap(8).children(|ui| {
                                ui.text("书库读写失败").muted();
                                if ui.button("重试").small().clicked() {
                                    client.retry();
                                }
                                if self.close_failed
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
                                open = shelf.grid(ui, client, width - 2.0 * (INSET + gutter));
                            });
                        }
                    });
            });
            ui.row().w_fill().h(footer_h).children(|_| {});
        });
        self.settings_button(
            ui,
            Rect::new(width - 34.0, height - footer_h, 26.0, footer_h),
        );
        if let Some((path, new_window)) = open {
            if new_window {
                self.open_in_new_window(Some(&path));
            } else {
                self.open_epub_file(&path);
            }
        }
        if self.shelf.is_none() || self.notice.is_some() {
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
