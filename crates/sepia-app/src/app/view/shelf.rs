use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use cpui::{Bitmap, Color, IconName, Key, Rect, Scrollbar, Ui};
use crossbeam_channel::Receiver;
use sepia_storage::{LibraryId, ShelfBook};

use super::{SepiaApp, contents::choose_book, icon_button, settings_shortcut, window_buttons};
use crate::app::library::Client;

#[derive(Default)]
pub(crate) struct Shelf {
    books: Vec<ShelfBook>,
    loading: Option<Receiver<Vec<ShelfBook>>>,
    removing: bool,
    query: String,
    sort: usize,
    filtered: Vec<usize>,
    covers: HashMap<LibraryId, Option<Bitmap>>,
    pending: HashMap<LibraryId, Receiver<Option<Bitmap>>>,
}

impl Shelf {
    pub(in crate::app) fn refresh(&mut self, client: &Client, remove: Option<LibraryId>) {
        self.removing = remove.is_some();
        self.loading = Some(client.shelf(remove));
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
        if let Some(rx) = &self.loading
            && let Ok(books) = rx.try_recv()
        {
            self.books = books;
            self.loading = None;
            self.filter();
            if std::mem::take(&mut self.removing) {
                ui.toast("已从书架移除，原文件和阅读记录已保留");
            }
        }
        self.pending.retain(|&id, rx| {
            if let Ok(cover) = rx.try_recv() {
                self.covers.insert(id, cover);
                false
            } else {
                true
            }
        });
    }

    fn grid(&mut self, ui: &mut Ui<'_>, client: &Client, width: f32) -> Option<PathBuf> {
        let cols = ((width / 170.).floor() as usize).max(1);
        let slot = (width - 12.) / cols as f32;
        let mut visible = HashSet::new();
        let mut open = None;
        let mut remove = None;
        ui.key((self.query.as_str(), self.sort, cols), |ui| {
            ui.list(self.filtered.len().div_ceil(cols))
                .row_height(266.)
                .fill()
                .scrollbar(Scrollbar::Auto)
                .scrollbar_gutter()
                .show(|ui, row| {
                    ui.row().w_fill().h(266.).children(|ui| {
                        for &i in self.filtered.iter().skip(row * cols).take(cols) {
                            let book = &self.books[i];
                            visible.insert(book.id);
                            if self.pending.len() < 3
                                && !self.pending.contains_key(&book.id)
                                && !self.covers.contains_key(&book.id)
                            {
                                self.pending.insert(book.id, client.cover(book));
                            }
                            let cover = self.covers.get(&book.id).and_then(Option::as_ref);
                            ui.key(book.id, |ui| {
                                let theme = ui.theme();
                                let (_, card) = ui
                                    .column()
                                    .w(slot)
                                    .h(254)
                                    .p(10)
                                    .gap(5)
                                    .rounded(8)
                                    .hover(|s| s.bg(theme.secondary))
                                    .children_with_response(|ui| {
                                        ui.row().w_fill().h(170).center().children(|ui| {
                                            if let Some(image) = cover {
                                                let (w, h) = image.size();
                                                let scale =
                                                    (170. / h as f32).min((slot - 24.) / w as f32);
                                                ui.image(image)
                                                    .size(w as f32 * scale, h as f32 * scale)
                                                    .alt("封面");
                                            } else {
                                                cloth_cover(ui, book, slot);
                                            }
                                        });
                                        if ui
                                            .button(&book.title)
                                            .ghost()
                                            .small()
                                            .w_fill()
                                            .aria_label(&book.title)
                                            .clicked()
                                        {
                                            open = Some(PathBuf::from(&book.path));
                                        }
                                        ui.row().w_fill().pl(6).children(|ui| {
                                            let author = if book.authors.is_empty() {
                                                "佚名"
                                            } else {
                                                &book.authors
                                            };
                                            ui.text(author).text_sm().muted().w_fill().truncate();
                                            if icon_button(ui, "从书架移除", IconName::Trash) {
                                                remove = Some(book.id);
                                            }
                                        });
                                    });
                                if card.clicked() {
                                    open = Some(PathBuf::from(&book.path));
                                }
                                if card.hovered() {
                                    ui.set_cursor(cpui::CursorIcon::Pointer);
                                }
                            });
                        }
                    });
                });
        });
        self.covers.retain(|id, _| visible.contains(id));
        if let Some(id) = remove {
            self.refresh(client, Some(id));
            return None;
        }
        open
    }
}

fn cloth_cover(ui: &mut Ui<'_>, book: &ShelfBook, slot: f32) {
    let colors = [0x52645b, 0x825444, 0x485d75, 0x775a67, 0x716549];
    let index = book.title.bytes().fold(0usize, |n, c| n + c as usize) % colors.len();
    let paper = Color::hex(0xfff5df);
    ui.column()
        .size(118f32.min(slot - 24.), 166)
        .rounded(3)
        .bg(Color::hex(colors[index]))
        .px(13)
        .py(18)
        .gap(8)
        .overflow_hidden()
        .children(|ui| {
            ui.column()
                .absolute()
                .left(5)
                .top(0)
                .bottom(0)
                .w(1)
                .bg(paper.alpha(0.32))
                .children(|_| {});
            ui.column()
                .w(22)
                .h(2)
                .bg(paper.alpha(0.72))
                .children(|_| {});
            ui.text(&book.title)
                .text_size(16)
                .text_color(paper)
                .font_semibold()
                .line_clamp(4);
            ui.spacer();
            ui.text("EPUB").text_sm().text_color(paper.alpha(0.8));
        });
}

fn empty(ui: &mut Ui<'_>, sample: &mut bool) {
    let t = ui.theme();
    ui.column().fill().center().gap(14).children(|ui| {
        ui.canvas(122, 80).paint(|p| {
            for (x, h, w, c) in [
                (14., 54., 17., 0x52645b),
                (34., 64., 18., 0x976248),
                (55., 48., 15., 0x52647c),
            ] {
                p.rounded(Rect::new(x, 69. - h, w, h), 2., Color::hex(c));
                for y in [59., 62.] {
                    p.rect(Rect::new(x + 3., y, w - 6., 1.), Color::hex(0xffefcb));
                }
            }
            p.line((76., 14.), (99., 66.), 14., Color::hex(0xb68b56));
            p.rounded(Rect::new(6., 69., 110., 3.), 1., t.foreground);
        });
        ui.text("打开第一本书").text_size(21).font_semibold();
        ui.text("将 EPUB 拖到这里，或从本地选择文件").muted();
        ui.row().gap(8).justify_center().children(|ui| {
            if ui
                .button("打开 EPUB")
                .primary()
                .icon(IconName::FolderOpen)
                .clicked()
            {
                choose_book(ui);
            }
            *sample = ui.button("试读样本").ghost().clicked();
        });
    });
}

impl SepiaApp {
    pub(in crate::app) fn show_shelf(&mut self) {
        if let Some(client) = &self.library {
            let mut shelf = Shelf::default();
            shelf.refresh(client, None);
            self.shelf = Some(shelf);
            self.search = None;
            self.marks = None;
            self.show_toc = false;
            self.set_toc_sliding(false);
        }
    }

    pub(super) fn shelf_window(&mut self, ui: &mut Ui<'_>) {
        let Some(shelf) = &mut self.shelf else { return };
        let Some(client) = &self.library else { return };
        shelf.poll(ui);
        let width = ui.window_size().0;
        let pad = if width < 620. { 16. } else { 36. };
        let mut open = None;
        let mut sample = false;
        let mut settings = ui.shortcut_pressed(settings_shortcut());
        let theme = ui.theme();
        let failed = client.failed();
        ui.column().fill().bg(theme.surface).children(|ui| {
            ui.row()
                .w_fill()
                .h(46)
                .px(10)
                .gap(6)
                .when(!self.settings.system_title_bar, |r| r.drag_window())
                .children(|ui| {
                    ui.text("Sepia").font_semibold().text_color(theme.accent);
                    ui.spacer();
                    settings |= icon_button(ui, "设置", IconName::Gear);
                    if !self.settings.system_title_bar {
                        window_buttons(ui, "关闭");
                    }
                });
            ui.column().fill().px(pad).pb(12).gap(14).children(|ui| {
                ui.row().w_fill().h(46).gap(10).children(|ui| {
                    ui.text("我的书架").font_semibold().text_size(24);
                    ui.text(format_args!("{} 本", shelf.books.len())).muted();
                    ui.spacer();
                    if (!shelf.books.is_empty() || failed)
                        && ui
                            .button("打开 EPUB")
                            .primary()
                            .icon(IconName::FolderOpen)
                            .clicked()
                    {
                        choose_book(ui);
                    }
                });
                if failed {
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.text("书库读写失败").muted();
                        if ui.button("重试").small().clicked() {
                            client.retry();
                        }
                        if self.close_failed && ui.button("仍然退出").small().ghost().clicked()
                        {
                            ui.close_window();
                        }
                    });
                }
                if shelf.books.is_empty() {
                    if shelf.loading.is_none() {
                        empty(ui, &mut sample);
                    } else if !failed {
                        ui.text("正在读取书架…").muted();
                    }
                    return;
                }
                ui.row().w_fill().gap(12).children(|ui| {
                    let changed = ui
                        .text_input(&mut shelf.query)
                        .w_fill()
                        .icon(IconName::Search)
                        .placeholder("按书名或作者筛选")
                        .aria_label("搜索书架")
                        .clearable()
                        .max_length(128)
                        .changed();
                    let sort = ui
                        .select(
                            &mut shelf.sort,
                            &[(0, "最近阅读"), (1, "按书名"), (2, "按作者")],
                        )
                        .w(114)
                        .aria_label("书架排序")
                        .changed();
                    if changed || sort || ui.key_pressed(Key::Escape) {
                        if ui.key_pressed(Key::Escape) {
                            shelf.query.clear();
                        }
                        shelf.filter();
                    }
                });
                if shelf.filtered.is_empty() {
                    ui.column().fill().center().children(|ui| {
                        ui.text("没有匹配的书籍").muted();
                    });
                } else {
                    open = shelf.grid(ui, client, width - pad * 2.);
                }
            });
        });
        if settings {
            self.open_settings(ui);
        }
        if sample {
            if !self.is_sample_mode {
                self.books = crate::app::load_samples();
                for entry in &mut self.books {
                    entry.id = sepia_core::BookId(self.next_book_id);
                    self.next_book_id += 1;
                }
                self.active_book_idx = 0;
                self.is_sample_mode = true;
            }
            self.shelf = None;
            self.activate_book();
        }
        if let Some(path) = open {
            self.open_epub_file(&path);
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
