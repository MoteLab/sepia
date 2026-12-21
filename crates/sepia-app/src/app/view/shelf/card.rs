use cpui::{Align, Bitmap, Color, IconName, Key, Sizing, Ui, accesskit::Role};
use sepia_storage::ShelfBook;

pub(super) const CARD_PAD: f32 = 8.0;

pub(super) enum BookAction {
    Open,
    Remove,
}

pub(super) struct Layout {
    pub width: f32,
    pub row_height: f32,
    pub compact: bool,
    cover_width: f32,
    cover_height: f32,
}

impl Layout {
    pub fn for_window(ui: &Ui<'_>) -> Self {
        // At high zoom a short viewport would show a cover without its title.
        let compact = ui.window_size().1 < 392.0;
        let (cover_width, cover_height) = if compact {
            (76.0, 104.0)
        } else {
            (136.0, 184.0)
        };
        let details = 60.0 * ui.theme().text_scale;
        let (width, height) = if compact {
            (278.0, details.max(cover_height))
        } else {
            (cover_width + 2.0 * CARD_PAD, cover_height + 8.0 + details)
        };
        Self {
            width,
            row_height: height + 2.0 * CARD_PAD + 20.0,
            compact,
            cover_width,
            cover_height,
        }
    }

    pub fn book_card(
        &self,
        ui: &mut Ui<'_>,
        book: &ShelfBook,
        cover: Option<&Bitmap>,
    ) -> Option<BookAction> {
        let theme = ui.theme();
        let author = if book.authors.is_empty() {
            "佚名"
        } else {
            &book.authors
        };
        let card = if self.compact { ui.row() } else { ui.column() };
        card.w(self.width)
            .p(CARD_PAD)
            .gap(if self.compact { 12 } else { 8 })
            .rounded(9)
            .hover(|s| s.bg(theme.secondary))
            .children(|ui| {
                self.book_cover(ui, book, cover);
                book_info(ui, book, author);
                card_actions(
                    ui,
                    book,
                    author,
                    self.width - self.cover_width - CARD_PAD + 6.0,
                )
            })
    }

    fn book_cover(&self, ui: &mut Ui<'_>, book: &ShelfBook, cover: Option<&Bitmap>) {
        let theme = ui.theme();
        let (width, height) = if let Some(image) = cover {
            let (w, h) = image.size();
            let scale = (self.cover_height / h as f32).min(self.cover_width / w as f32);
            (w as f32 * scale, h as f32 * scale)
        } else {
            (self.cover_width, self.cover_height)
        };
        ui.column()
            .size(self.cover_width, self.cover_height)
            .justify_end()
            .children(|ui| {
                ui.column()
                    .size(width, height)
                    .rounded(5)
                    .shadow(5, 2, theme.shadow)
                    .overflow_hidden()
                    .children(|ui| {
                        if let Some(image) = cover {
                            ui.image(image).size(width, height).alt("封面");
                        } else {
                            cloth_cover(ui, book, self.compact);
                        }
                        ui.column()
                            .absolute()
                            .inset(0)
                            .rounded(5)
                            .border(1, theme.foreground.alpha(0.09))
                            .children(|_| {});
                    });
            });
    }
}

fn book_info(ui: &mut Ui<'_>, book: &ShelfBook, author: &str) {
    let theme = ui.theme();
    ui.column().w_fill().gap(3).children(|ui| {
        ui.text(&book.title)
            .w_fill()
            .font_medium()
            .text_size(14)
            .line_height(20)
            .line_clamp(2);
        ui.row().w_fill().gap(6).children(|ui| {
            ui.text(author).w_fill().text_sm().muted().truncate();
            if let Some(fraction) = book.progress {
                // A rounded percentage must not mark a long book as finished early.
                let percent = fraction * 100.0;
                let label = if percent > 0.0 && percent < 1.0 {
                    ui.text("<1%")
                } else if percent < 100.0 {
                    ui.text(format_args!("{:.0}%", percent.min(99.0)))
                } else {
                    ui.text("100%")
                };
                label.text_sm().tabular_nums(true).muted();
            }
        });
        if let Some(fraction) = book.progress {
            ui.row().w_fill().h(3).rounded(2).bg_muted().children(|ui| {
                ui.row()
                    .w(Sizing::Percent(fraction))
                    .h_fill()
                    .rounded(2)
                    .bg(theme.accent)
                    .children(|_| {});
            });
        }
    });
}

fn card_actions(
    ui: &mut Ui<'_>,
    book: &ShelfBook,
    author: &str,
    menu_right: f32,
) -> Option<BookAction> {
    // One keyboard and pointer target for the entire card, with a separate
    // menu button above it. The title stays free to wrap like normal text.
    let card = ui.column().absolute().inset(0).children(|ui| {
        ui.canvas(Sizing::FILL, Sizing::FILL)
            .keys(&[Key::Enter, Key::Space])
            .rounded(9)
            .aria_role(Role::Button)
            .aria_label(&book.title)
            .aria_description(author)
            .paint(|_| {})
    });
    if card.hovered() {
        ui.set_cursor(cpui::CursorIcon::Pointer);
    }
    let show_more = ui.animate("more", f32::from(card.hovered() || card.focused()));
    let more = ui
        .column()
        .absolute()
        .top(CARD_PAD + 6.0)
        .right(menu_right)
        .bg_surface()
        .rounded_md()
        .opacity(show_more)
        .hover(|s| s.opacity(1.0))
        .focus_within(|s| s.opacity(1.0))
        .children(|ui| {
            ui.button("更多操作")
                .small()
                .ghost()
                .icon(IconName::More)
                .icon_only()
                .aria_description(&book.title)
                .tooltip("更多操作")
                .response()
        });
    let menu = ui
        .dropdown_menu(&more)
        .align(Align::End)
        .children(book_menu);
    let context = ui.context_menu(&card).children(book_menu);
    if card.clicked()
        || ui.key_pressed_on(&card, Key::Enter)
        || ui.key_pressed_on(&card, Key::Space)
    {
        Some(BookAction::Open)
    } else {
        menu.or(context).flatten()
    }
}

fn book_menu(ui: &mut Ui<'_>) -> Option<BookAction> {
    if ui.menu_item("打开书籍").icon(IconName::FileOpen).clicked() {
        return Some(BookAction::Open);
    }
    if ui
        .menu_item("从书架移除")
        .icon(IconName::Trash)
        .danger()
        .clicked()
    {
        return Some(BookAction::Remove);
    }
    None
}

fn cloth_cover(ui: &mut Ui<'_>, book: &ShelfBook, compact: bool) {
    let colors = [0x52645b, 0x825444, 0x485d75, 0x775a67, 0x716549];
    let index = book.title.bytes().fold(0usize, |n, c| n + c as usize) % colors.len();
    let paper = Color::hex(0xfff5df);
    ui.column()
        .fill()
        .bg(Color::hex(colors[index]))
        .px(if compact { 9 } else { 13 })
        .py(if compact { 10 } else { 18 })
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
                .text_size(if compact { 12 } else { 16 })
                .text_color(paper)
                .font_semibold()
                .line_clamp(4);
            if !compact {
                ui.spacer();
                ui.text("EPUB").text_sm().text_color(paper.alpha(0.8));
            }
        });
}
