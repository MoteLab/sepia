use cpui::{Bitmap, Color, IconName, Key, Path, Rect, Shortcut, Sizing, Ui, accesskit::Role};
use sepia_storage::ShelfBook;

pub(super) const CARD_PAD: f32 = 8.0;
const TITLE_LINE_HEIGHT: f32 = 20.0;
const TITLE_LINES: u32 = 2;

pub(super) enum BookAction {
    Open,
    OpenNewWindow,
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
    pub fn for_window(ui: &Ui<'_>, available: f32) -> Self {
        // At high zoom a short viewport would show a cover without its title.
        let compact = ui.window_size().1 < 392.0;
        let (cover_width, cover_height) = if compact {
            (76.0, 104.0)
        } else {
            // Keep three columns at the minimum desktop width and leave at
            // least eight logical pixels between adjacent keyboard targets.
            let columns = ((available + 8.) / 158.).floor().clamp(1., 3.);
            let cover = ((available + 8.) / columns - 8. - 2. * CARD_PAD)
                .floor()
                .clamp(76., 146.);
            (cover, (cover * 196. / 146.).round())
        };
        // Reserve room for a two-line title, author/progress row, and progress bar.
        let details = (TITLE_LINE_HEIGHT * TITLE_LINES as f32 + 22.0) * ui.theme().text_scale + 6.0;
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
            .rounded(11)
            .hover(|s| s.bg(theme.secondary))
            .children(|ui| {
                self.book_cover(ui, book, cover);
                book_info(ui, book, author);
                card_actions(ui, book, author)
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
                    .rounded(6)
                    .shadow(8, 3, theme.shadow)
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
    let title_height = TITLE_LINE_HEIGHT * TITLE_LINES as f32 * theme.text_scale;
    ui.column().w_fill().gap(3).children(|ui| {
        ui.column()
            .w_fill()
            .h(title_height)
            .overflow_hidden()
            .children(|ui| {
                ui.text(&book.title)
                    .w_fill()
                    .font_medium()
                    .text_size(15)
                    .line_height(TITLE_LINE_HEIGHT)
                    .line_clamp(TITLE_LINES);
            });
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
            ui.row().w_fill().h(2).rounded(1).bg_muted().children(|ui| {
                ui.row()
                    .w(Sizing::Percent(fraction))
                    .h_fill()
                    .rounded(2)
                    .bg(theme.accent)
                    .children(|_| {});
            });
        } else {
            ui.row().w_fill().h(3).children(|_| {});
        }
    });
}

fn card_actions(ui: &mut Ui<'_>, book: &ShelfBook, author: &str) -> Option<BookAction> {
    // One keyboard and pointer target for the entire card. The title stays free
    // to wrap like normal text.
    let card = ui.column().absolute().inset(0).children(|ui| {
        ui.canvas(Sizing::FILL, Sizing::FILL)
            .keys(&[Key::Enter, Key::Space, Key::Delete])
            .rounded(9)
            .aria_role(Role::Button)
            .aria_label(&book.title)
            .aria_description(format_args!("{author}，按 Delete 从书架移除"))
            .paint(|_| {})
    });
    if card.hovered() {
        ui.set_cursor(cpui::CursorIcon::Pointer);
    }
    let context = ui.context_menu(&card).children(book_menu);
    if ui.key_pressed_on(&card, Key::Delete) {
        Some(BookAction::Remove)
    } else if card.clicked()
        || ui.key_pressed_on(&card, Key::Enter)
        || ui.key_pressed_on(&card, Key::Space)
    {
        Some(BookAction::Open)
    } else {
        context.flatten()
    }
}

fn book_menu(ui: &mut Ui<'_>) -> Option<BookAction> {
    if ui.menu_item("打开书籍").icon(IconName::FileOpen).clicked() {
        return Some(BookAction::Open);
    }
    if ui
        .menu_item("在新窗口打开")
        .icon(IconName::ExternalLink)
        .clicked()
    {
        return Some(BookAction::OpenNewWindow);
    }
    if ui
        .menu_item("从书架移除")
        .icon(IconName::Trash)
        .shortcut(Shortcut::new(Key::Delete))
        .danger()
        .clicked()
    {
        return Some(BookAction::Remove);
    }
    None
}

fn cloth_cover(ui: &mut Ui<'_>, book: &ShelfBook, compact: bool) {
    // A stable cloth color and foil pattern keep books without artwork
    // distinguishable. No title-dependent texture or thumbnail is cached.
    const COLORS: [u32; 7] = [
        0x35594f, 0x8d503d, 0x38536e, 0x734259, 0x776042, 0x444463, 0x30666c,
    ];
    let seed = book
        .title
        .bytes()
        .fold(0_u32, |n, b| n.wrapping_mul(31).wrapping_add(u32::from(b)));
    let cloth = Color::hex(COLORS[seed as usize % COLORS.len()]);
    let foil = Color::hex(0xffe6b4);
    let size = if compact { 12 } else { 17 };
    ui.column()
        .fill()
        .bg(cloth)
        .overflow_hidden()
        .children(|ui| {
            ui.column().absolute().inset(0).children(|ui| {
                ui.canvas(Sizing::FILL, Sizing::FILL)
                    .pointer_events_none()
                    .paint(|p| {
                        let (w, h) = p.size();
                        let s = w / 144.;
                        let top = h * 0.65;
                        let center = match (seed / 7) % 3 {
                            0 => w * 0.24,
                            1 => w * 0.78,
                            _ => w * 0.52,
                        };
                        for i in 0..9 {
                            let y = top + i as f32 * 5. * s;
                            let mut line = Path::new();
                            line.move_to(0., y + 22. * s).cubic_to(
                                w * 0.33,
                                y + 18. * s,
                                center,
                                y - 24. * s,
                                w,
                                y,
                            );
                            p.stroke_path(&line, cpui::StrokeStyle::new(0.85), foil.alpha(0.43));
                        }
                        p.circle((center, top - 19. * s), 7.5 * s, 1.25, foil.alpha(0.85));
                        p.rect(Rect::new(0., 0., 6. * s, h), Color::hex(0).alpha(0.13));
                        p.rect(Rect::new(7. * s, 0., 1., h), foil.alpha(0.28));
                        p.rect(Rect::new(17. * s, 16. * s, 23. * s, 1.5), foil.alpha(0.85));
                    });
            });
            ui.column()
                .fill()
                .pl(if compact { 10 } else { 17 })
                .pr(9)
                .pt(if compact { 15 } else { 26 })
                .children(|ui| {
                    ui.text(&book.title)
                        .text_size(size)
                        .text_color(Color::hex(0xfff6df))
                        .font_semibold()
                        .line_clamp(3);
                });
        });
}
