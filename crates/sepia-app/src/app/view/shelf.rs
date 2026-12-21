mod card;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use cpui::{Align, Bitmap, Color, IconName, Key, Rect, Scrollbar, Shortcut, Theme, Ui};
use crossbeam_channel::Receiver;
use sepia_core::ThemeKind;
use sepia_storage::{LibraryId, ShelfBook};

use super::{INSET, STATUSBAR_H, SepiaApp, TOOLBAR_H, contents::choose_book, window_buttons};
use crate::app::{library::Client, window::app_icon};

use card::{BookAction, CARD_PAD};

const SORTS: [&str; 3] = ["最近阅读", "按书名", "按作者"];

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
        self.removing |= remove.is_some();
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

    fn toolbar(&mut self, ui: &mut Ui<'_>, pad: f32) {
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
            if ui
                .button("打开 EPUB")
                .outline()
                .icon(IconName::FolderOpen)
                .when(compact, |button| button.icon_only())
                .tooltip(format_args!("打开 EPUB　{}", Shortcut::command('o')))
                .clicked()
            {
                choose_book(ui);
            }
        });
    }

    fn sort_menu(&mut self, ui: &mut Ui<'_>, compact: bool) {
        let selected = SORTS[self.sort];
        let trigger = ui
            .button(selected)
            .ghost()
            .icon_end(IconName::ChevronDown)
            .when(compact, |button| button.icon(IconName::Sort).icon_only())
            .aria_label("书架排序")
            .aria_description(selected)
            .tooltip(format_args!("书架排序 · {selected}"))
            .response();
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

    fn grid(&mut self, ui: &mut Ui<'_>, client: &Client, width: f32) -> Option<PathBuf> {
        // Reserve the scrollbar gutter even when the last row fits.
        let available = width - 12.0;
        let layout = card::Layout::for_window(ui);
        let cols = ((available / (layout.width + 8.0)).floor() as usize).max(1);
        let gap = (available / cols as f32 - layout.width).max(0.0);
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
                                    let cover = self.covers.get(&book.id).and_then(Option::as_ref);
                                    let action =
                                        ui.key(book.id, |ui| layout.book_card(ui, book, cover));
                                    match action {
                                        Some(BookAction::Open) => {
                                            open = Some(PathBuf::from(&book.path))
                                        }
                                        Some(BookAction::Remove) => remove = Some(book.id),
                                        None => {}
                                    }
                                }
                            });
                    });
            },
        );
        self.covers.retain(|id, _| visible.contains(id));
        if let Some(id) = remove {
            self.refresh(client, Some(id));
            return None;
        }
        open
    }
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
                .tooltip(format_args!("打开 EPUB　{}", Shortcut::command('o')))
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
        let (width, height) = ui.window_size();
        let pad = if width < 620.0 { 16.0 } else { 24.0 };
        let theme = ui.theme();
        let footer_h = STATUSBAR_H.max(theme.control_height_sm + 2.0);
        let mut open = None;
        let mut sample = false;
        let mut cycle_theme = false;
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
                            shelf.toolbar(ui, pad);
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
                            if shelf.loading.is_none() {
                                empty(ui, &mut sample);
                            } else if !failed {
                                ui.column().fill().center().children(|ui| {
                                    ui.text("正在读取书架…").muted();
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
            let controls = Theme {
                foreground: theme.muted_foreground,
                ..theme
            };
            ui.with_theme(controls, |ui| {
                ui.row().w_fill().h(footer_h).pl(8).pr(38).children(|ui| {
                    if !shelf.books.is_empty() {
                        sample = ui.button("试读样本").small().ghost().clicked();
                    }
                    ui.spacer();
                    cycle_theme = ui
                        .button("切换阅读主题")
                        .icon(IconName::Contrast)
                        .icon_only()
                        .small()
                        .ghost()
                        .tooltip(format_args!(
                            "切换阅读主题 · 当前为{}",
                            self.settings.theme.label()
                        ))
                        .clicked();
                });
            });
        });
        self.settings_button(
            ui,
            Rect::new(width - 34.0, height - footer_h, 26.0, footer_h),
        );
        if cycle_theme {
            let kinds = ThemeKind::ALL;
            let current = kinds
                .iter()
                .position(|&kind| kind == self.settings.theme)
                .unwrap();
            self.set_theme(kinds[(current + 1) % kinds.len()]);
            self.save_settings();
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
