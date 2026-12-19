mod controls;

use cpui::{Color, IconName, Key, Rect, Scrollbar, Theme, Ui, accesskit::Role};
use sepia_core::ThemeKind;

use super::{
    SepiaApp, contents_shortcut, release_pointer_focus, settings_shortcut, theme_tile::theme_tile,
    window_buttons,
};
use crate::app::settings::{Settings, TocLayout, ZOOM_LEVELS};
use crate::presentation::ReadingMode;
use controls::{choice, group, number, reset_button, toggle};

const HEADER_H: f32 = 52.0;
const NAV_W: f32 = 200.0;
const GROUP_INSET: f32 = 14.0;
const GROUP_GAP: f32 = 16.0;
const HEADING_H: f32 = 26.0;

// Search and pressed choices have less contrast than the surrounding panel.
fn control_text(theme: Theme) -> Color {
    theme.muted_foreground.mix(theme.foreground, 0.2)
}

#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
enum Section {
    #[default]
    Appearance,
    Typography,
    Shortcuts,
}

impl Section {
    const ALL: [Self; 3] = [Self::Appearance, Self::Typography, Self::Shortcuts];

    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Typography => "排版",
            Self::Shortcuts => "快捷键",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Appearance => IconName::Contrast,
            Self::Typography => IconName::AlignLeft,
            Self::Shortcuts => IconName::Keyboard,
        }
    }
}

#[derive(Default)]
pub(crate) struct SettingsView {
    section: Section,
    pub query: String,
    // Kept across native title-bar changes, which create a new CPUI surface.
    scroll_offset: f32,
}

impl SettingsView {
    pub(in crate::app) fn dismiss(&mut self) {
        self.query.clear();
        self.scroll_offset = 0.0;
    }

    fn sidebar(&mut self, ui: &mut Ui<'_>, width: f32) {
        let theme = ui.theme();
        ui.column()
            .w(width)
            .h_fill()
            .pt(12)
            .px(8)
            .gap(8)
            .bg(theme.secondary)
            .children(|ui| {
                let search = Theme {
                    muted_foreground: control_text(theme),
                    ..theme
                };
                ui.with_theme(search, |ui| {
                    ui.row()
                        .w_fill()
                        .min_h(28)
                        .px(6)
                        .bg_muted()
                        .rounded(6)
                        .focus_within(|style| style.bg(theme.surface).ring(1, theme.accent))
                        .children(|ui| {
                            ui.text_input(&mut self.query)
                                .unframed()
                                .w_fill()
                                .icon(IconName::Search)
                                .placeholder("搜索设置")
                                .clearable()
                                .max_length(64)
                                .aria_label("搜索设置");
                        });
                });
                let nav = Theme {
                    radius_sm: 8.0,
                    muted_foreground: theme.foreground,
                    ..theme
                };
                ui.with_theme(nav, |ui| {
                    ui.column().w_fill().gap(3).children(|ui| {
                        let mut active = self.query.trim().is_empty().then_some(self.section);
                        for section in Section::ALL {
                            let item = ui
                                .sidebar_item(&mut active, Some(section), section.label())
                                .icon(section.icon())
                                .response();
                            if item.clicked() || item.changed() {
                                if !item.focused() {
                                    ui.clear_focus();
                                }
                                self.section = section;
                                self.query.clear();
                            }
                        }
                    })
                });
                ui.column()
                    .absolute()
                    .right(0)
                    .top(0)
                    .bottom(0)
                    .w(1)
                    .bg(theme.border)
                    .children(|_| {});
            });
    }
}

impl SepiaApp {
    pub(super) fn settings_button(&mut self, ui: &mut Ui<'_>, bounds: Rect) {
        const SIDE: f32 = 17.0;
        let theme = ui.theme();
        let button = ui
            .column()
            .absolute()
            .left(bounds.x)
            .top(bounds.y)
            .children(|ui| {
                ui.canvas(bounds.w, bounds.h)
                    .rounded(6)
                    .keys(&[Key::Space, Key::Enter])
                    .aria_role(Role::Button)
                    .aria_label("设置")
                    .paint(|p| {
                        let active = p.response().hovered() || p.response().pressed();
                        let ink = if active {
                            let fill = if theme.is_dark() {
                                Color::hex(0xffffff).alpha(0.12)
                            } else {
                                Color::hex(0x000000).alpha(0.08)
                            };
                            p.rounded(Rect::new(0.0, 4.0, bounds.w, bounds.h - 8.0), 6.0, fill);
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        };
                        // The gear's teeth occupy about 14 logical pixels of its 17px grid.
                        p.icon(
                            IconName::Gear,
                            Rect::new((bounds.w - SIDE) / 2.0, (bounds.h - SIDE) / 2.0, SIDE, SIDE),
                            ink,
                        );
                    })
            });
        let shortcut = settings_shortcut();
        ui.tooltip_with(&button, format_args!("打开设置　{shortcut}"))
            .delay(std::time::Duration::from_millis(500));
        if button.clicked()
            || ui.shortcut_pressed(shortcut)
            || ui.key_pressed_on(&button, Key::Enter)
            || ui.key_pressed_on(&button, Key::Space)
        {
            release_pointer_focus(ui);
            self.open_settings(ui);
        }
    }

    pub(super) fn settings_window(&mut self, ui: &mut Ui<'_>) {
        if ui.key_pressed(Key::Escape) {
            if self.settings_view.query.is_empty() {
                ui.request_close();
            } else {
                self.settings_view.query.clear();
            }
        }

        let base = ui.theme();
        let theme = Theme {
            radius_lg: 12.0,
            accent_foreground: Color::hex(0xffffff),
            ..base
        };
        let first = ui.local_mut("settings-open", || true, std::mem::take);
        let width = ui.window_size().0;
        // Leave enough space for the controls at high zoom on a small monitor.
        let sidebar_width = (width - 360.0).clamp(112.0, NAV_W);
        let right = width - sidebar_width;
        let padding = if right < 340.0 { 12.0 } else { 20.0 };
        let inset = ((right - 680.0) / 2.0).max(padding);
        let framed = !self.settings.system_title_bar && !ui.window_maximized();
        ui.with_theme(theme, |ui| {
            ui.row()
                .fill()
                .bg_surface()
                .overflow_hidden()
                .when(framed, |row| row.border(1, theme.border_strong).rounded(8))
                .children(|ui| {
                    self.settings_view.sidebar(ui, sidebar_width);
                    ui.column().fill().children(|ui| {
                        self.settings_header(ui, padding);
                        let section = self.settings_view.section;
                        let query = self.settings_view.query.trim().to_owned();
                        ui.key((section, &query), |ui| {
                            let (_, body) = ui
                                .scroll()
                                .fill()
                                .scrollbar(Scrollbar::Auto)
                                .px(inset)
                                .pb(24)
                                .gap(GROUP_GAP)
                                .children_with_response(|ui| {
                                    self.settings_content(ui, section, &query)
                                });
                            if first && self.settings_view.scroll_offset > 0.0 {
                                ui.set_scroll_offset(&body, self.settings_view.scroll_offset);
                            }
                            self.settings_view.scroll_offset = ui.scroll_offset(&body);
                            if self.settings_view.scroll_offset > 0.5 {
                                ui.row()
                                    .absolute()
                                    .top(HEADER_H - 1.0)
                                    .left(0)
                                    .right(0)
                                    .h(1)
                                    .bg(theme.border)
                                    .children(|_| {});
                            }
                        });
                    });
                });
        });
    }

    fn settings_header(&self, ui: &mut Ui<'_>, padding: f32) {
        let focused = ui.window_focused();
        let heading = if self.settings_view.query.trim().is_empty() {
            self.settings_view.section.label()
        } else {
            "搜索结果"
        };
        ui.row()
            .w_fill()
            .h(HEADER_H)
            .pl(padding)
            .pr(12)
            .gap(4)
            .when(!focused, |row| row.muted())
            .when(!self.settings.system_title_bar, |row| row.drag_window())
            .children(|ui| {
                ui.text("设置").muted();
                let muted = ui.theme().muted_foreground;
                ui.icon(IconName::ChevronRight).size(12).text_color(muted);
                ui.text(heading).truncate();
                ui.spacer();
                if !self.settings.system_title_bar {
                    window_buttons(ui, "关闭设置");
                }
            });
    }

    fn settings_content(&mut self, ui: &mut Ui<'_>, section: Section, query: &str) {
        use Setting::*;
        let mut found = false;
        let defaults = Settings::default();
        if section == Section::Appearance || !query.is_empty() {
            let filter = if "外观".contains(query) { "" } else { query };
            if "阅读主题".contains(filter)
                || ThemeKind::ALL
                    .iter()
                    .any(|theme| theme.label().contains(filter))
            {
                self.theme_choices(ui);
                found = true;
            }
            found |= self.settings_group(
                ui,
                &defaults,
                filter,
                "界面",
                &[Zoom, StatusBar, Motion, TitleBar, Contents],
            );
        }
        if section == Section::Typography || !query.is_empty() {
            let filter = if "排版".contains(query) { "" } else { query };
            found |= self.settings_group(
                ui,
                &defaults,
                filter,
                "正文",
                &[Mode, FontSize, LineHeight, LineWidth],
            );
            found |= self.settings_group(ui, &defaults, filter, "页边距", &[MarginX, MarginY]);
        }
        if section == Section::Shortcuts || !query.is_empty() {
            found |= shortcuts(ui, query);
        }
        if !found {
            ui.text("没有匹配的设置").muted();
        }
    }

    fn theme_choices(&mut self, ui: &mut Ui<'_>) {
        let width = ui.available_width();
        let columns = if width < 360.0 { 2 } else { 4 };
        let theme = ui.theme();
        let tile_w = ((width - (columns as f32 + 1.0) * GROUP_INSET) / columns as f32).floor();
        let thumb_h = (tile_w * 0.625).round();
        ui.column().w_fill().children(|ui| {
            ui.row().w_fill().h(HEADING_H).gap(8).children(|ui| {
                ui.text("阅读主题").text_sm().muted();
                if self.settings.theme != ThemeKind::Sepia && reset_button(ui, "阅读主题") {
                    self.set_theme(ThemeKind::Sepia);
                }
            });
            // The focus outline is outside the preview, within the grid gutter.
            ui.grid_cols(columns)
                .w_fill()
                .p(GROUP_INSET - 3.0)
                .gap(GROUP_INSET - 6.0)
                .bg(theme.secondary)
                .rounded_lg()
                .children(|ui| {
                    for kind in ThemeKind::ALL {
                        if theme_tile(ui, kind, self.settings.theme == kind, thumb_h) {
                            self.set_theme(kind);
                        }
                    }
                });
        });
    }

    fn settings_group(
        &mut self,
        ui: &mut Ui<'_>,
        defaults: &Settings,
        query: &str,
        heading: &str,
        items: &[Setting],
    ) -> bool {
        let mut visible = items
            .iter()
            .copied()
            .filter(|item| heading.contains(query) || item.matches(query))
            .peekable();
        if visible.peek().is_none() {
            return false;
        }
        group(ui, heading, |ui| {
            for (index, item) in visible.enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.key(item, |ui| self.setting_row(ui, item, defaults));
            }
        });
        true
    }

    fn setting_row(&mut self, ui: &mut Ui<'_>, item: Setting, defaults: &Settings) {
        use Setting::*;
        let typography = &self.settings.typography;
        let original = &defaults.typography;
        match item {
            Zoom => {
                if let Some(zoom) = choice(
                    ui,
                    item,
                    self.settings.zoom_percent,
                    defaults.zoom_percent,
                    &ZOOM_LEVELS,
                ) {
                    self.settings.zoom_percent = zoom;
                    ui.set_zoom(self.settings.zoom());
                }
            }
            StatusBar => {
                toggle(ui, item, &mut self.settings.status_bar, defaults.status_bar);
            }
            Motion => {
                toggle(ui, item, &mut self.settings.motion, defaults.motion);
            }
            TitleBar => {
                if toggle(
                    ui,
                    item,
                    &mut self.settings.system_title_bar,
                    defaults.system_title_bar,
                ) {
                    self.change_title_bar(ui);
                }
            }
            Contents => {
                if let Some(layout) = choice(
                    ui,
                    item,
                    self.settings.toc_layout,
                    defaults.toc_layout,
                    &TocLayout::CHOICES,
                ) {
                    self.settings.toc_layout = layout;
                }
            }
            Mode => {
                if let Some(mode) = choice(
                    ui,
                    item,
                    self.settings.mode,
                    defaults.mode,
                    &ReadingMode::CHOICES,
                ) {
                    self.set_mode(mode);
                }
                if self
                    .settings
                    .mode
                    .effective(self.viewport_phys.0, self.scale_factor)
                    != self.settings.mode
                {
                    ui.row().w_fill().pb(8).children(|ui| {
                        ui.text("可用宽度不足，暂以单页显示").text_sm().muted();
                    });
                }
            }
            FontSize => {
                if let Some(size) = number(
                    ui,
                    item,
                    typography.font_size,
                    original.font_size,
                    12.0..=36.0,
                    1.0,
                ) {
                    self.adjust_font_size(size.round() - typography.font_size);
                }
            }
            LineHeight => {
                if let Some(height) = number(
                    ui,
                    item,
                    typography.line_height_ratio,
                    original.line_height_ratio,
                    1.2..=2.2,
                    0.05,
                ) {
                    self.adjust_line_height(height);
                }
            }
            LineWidth => {
                toggle(
                    ui,
                    item,
                    &mut self.settings.limit_line_width,
                    defaults.limit_line_width,
                );
            }
            MarginX => {
                if let Some(margin) = number(
                    ui,
                    item,
                    typography.margin_x,
                    original.margin_x,
                    16.0..=160.0,
                    4.0,
                ) {
                    self.adjust_margin_x(margin);
                }
            }
            MarginY => {
                if let Some(margin) = number(
                    ui,
                    item,
                    typography.margin_y,
                    original.margin_y,
                    16.0..=100.0,
                    4.0,
                ) {
                    self.adjust_margin_y(margin);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Setting {
    Zoom,
    StatusBar,
    Motion,
    TitleBar,
    Contents,
    Mode,
    FontSize,
    LineHeight,
    LineWidth,
    MarginX,
    MarginY,
}

impl Setting {
    fn label(self) -> &'static str {
        match self {
            Self::Zoom => "缩放比例",
            Self::StatusBar => "状态栏",
            Self::Motion => "动态效果",
            Self::TitleBar => "系统标题栏",
            Self::Contents => "目录遮盖",
            Self::Mode => "阅读模式",
            Self::FontSize => "字号",
            Self::LineHeight => "行距",
            Self::LineWidth => "限制行宽",
            Self::MarginX => "左右页边距",
            Self::MarginY => "上下页边距",
        }
    }

    fn description(self) -> Option<&'static str> {
        match self {
            Self::Zoom => Some("同时缩放界面和正文"),
            Self::StatusBar => Some("显示页码或滚动进度，多章节书籍还可显示章节号和总进度"),
            Self::Motion => Some("目录和控件切换时播放过渡动画"),
            Self::TitleBar => Some("由系统绘制标题栏和窗口边框"),
            Self::Contents => Some("目录与正文并排时会重新分页"),
            Self::LineWidth => Some("每栏最多约 42 个全角字，关闭后使用全宽"),
            _ => None,
        }
    }

    fn matches(self, query: &str) -> bool {
        self.label().contains(query)
            || self.description().is_some_and(|hint| hint.contains(query))
            || match self {
                Self::Mode => ReadingMode::CHOICES
                    .iter()
                    .any(|(_, name)| name.contains(query)),
                Self::Contents => {
                    TocLayout::CHOICES
                        .iter()
                        .any(|(_, name)| name.contains(query))
                        || "不遮盖".contains(query)
                }
                Self::FontSize => "字体大小".contains(query),
                Self::LineHeight => "行高".contains(query),
                _ => false,
            }
    }
}

fn shortcuts(ui: &mut Ui<'_>, query: &str) -> bool {
    let contents = contents_shortcut().to_string();
    let settings = settings_shortcut().to_string();
    let apple = cfg!(target_vendor = "apple");
    let items = [
        ("展开或收起目录", contents.as_str()),
        ("搜索本书", if apple { "⌘F" } else { "Ctrl + F" }),
        ("添加书签", if apple { "⌘D" } else { "Ctrl + D" }),
        ("打开设置", settings.as_str()),
        ("上一页", "← / Page Up"),
        ("下一页", "→ / Page Down / Space"),
        ("上一章", if apple { "⌥←" } else { "Ctrl + ←" }),
        ("下一章", if apple { "⌥→" } else { "Ctrl + →" }),
        ("本章开头", "Home"),
        ("本章末尾", "End"),
        ("收起目录或关闭设置", "Esc"),
    ];
    let query = query.to_ascii_lowercase();
    let mut rows = items
        .iter()
        .filter(|(label, key)| {
            "快捷键".contains(&query)
                || label.contains(&query)
                || key.to_ascii_lowercase().contains(&query)
        })
        .peekable();
    if rows.peek().is_none() {
        return false;
    }
    group(ui, "快捷键", |ui| {
        for (i, (label, key)) in rows.enumerate() {
            if i > 0 {
                ui.separator();
            }
            ui.row().w_fill().min_h(39).children(|ui| {
                ui.text(label).truncate();
                ui.spacer();
                ui.kbd(key);
            });
        }
    });
    true
}
