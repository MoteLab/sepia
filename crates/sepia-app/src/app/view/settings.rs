mod controls;
mod fonts;

use cpui::{
    Color, FillRule, IconName, Key, Motion, Path, Place, Rect, Scrollbar, Theme, Ui,
    accesskit::Role,
};
use sepia_core::{SubpixelMode, ThemeKind};

use super::{SepiaApp, contents_shortcut, icon_control, settings_shortcut, theme_tile::theme_tile};
use crate::app::settings::{Settings, TocLayout, ZOOM_LEVELS};
use crate::presentation::ReadingMode;
use controls::{choice, group, number, reset_button, toggle};

const PANEL_SIZE: (f32, f32) = (800.0, 560.0);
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
    open: bool,
    shown: f32,
    section: Section,
    pub query: String,
    scroll_offset: f32,
}

impl SettingsView {
    pub(super) fn open_typography(&mut self) {
        self.open = true;
        self.section = Section::Typography;
        self.query.clear();
        self.scroll_offset = 0.;
    }

    pub(super) fn visible(&self) -> bool {
        self.open || self.shown > 0.0
    }

    fn search(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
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
    }

    fn sidebar(&mut self, ui: &mut Ui<'_>, width: f32) {
        let theme = ui.theme();
        ui.column()
            .w(width)
            .h_fill()
            .pt(16)
            .px(12)
            .gap(16)
            .bg(theme.secondary)
            .children(|ui| {
                self.search(ui);
                let nav = Theme {
                    radius_sm: 8.0,
                    row_height: 36.,
                    muted: theme
                        .surface
                        .mix(theme.accent, if theme.is_dark() { 0.2 } else { 0.12 }),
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
        if self.settings_view.visible() || self.note.is_some() {
            return;
        }
        if button.clicked()
            || ui.shortcut_pressed(shortcut)
            || ui.key_pressed_on(&button, Key::Enter)
            || ui.key_pressed_on(&button, Key::Space)
        {
            ui.clear_focus();
            self.settings_view.open = true;
            ui.request_repaint();
        }
    }

    fn close_settings(&mut self, ui: &mut Ui<'_>) {
        self.settings_view.open = false;
        ui.clear_focus();
        self.save_settings();
        ui.request_repaint();
    }

    pub(super) fn settings_popup(&mut self, ui: &mut Ui<'_>) {
        if self.settings_view.open && ui.key_pressed(Key::Escape) {
            if self.settings_view.query.is_empty() {
                self.close_settings(ui);
            } else {
                self.settings_view.query.clear();
            }
        }
        let open = self.settings_view.open;
        let shown = ui.animate_with(
            "settings-panel",
            f32::from(open),
            Motion::new(0.18).ease_in_out(),
        );
        let previous = std::mem::replace(&mut self.settings_view.shown, shown);
        if shown <= 0.0 {
            // Keep the last page intact during fade-out. Re-enable the background
            // only after the scrim has finished intercepting input.
            if previous > 0.0 {
                self.settings_view.query.clear();
                self.settings_view.scroll_offset = 0.0;
                ui.request_repaint();
            }
            return;
        }

        let theme = Theme {
            radius_lg: 12.0,
            disabled_opacity: 1.0,
            ..ui.theme()
        };
        let (win_w, win_h) = ui.window_size();
        let margin = if win_w < 600.0 || win_h < 460.0 {
            12.0
        } else {
            24.0
        };
        let width = PANEL_SIZE.0.min(win_w - 2.0 * margin);
        let height = PANEL_SIZE.1.min(win_h - 2.0 * margin);
        let cutout = Rect::new((win_w - width) * 0.5, (win_h - height) * 0.5, width, height);
        let scrim = theme.scrim.alpha(theme.scrim.a * shown);
        let ((close, panel), backdrop) = ui.with_theme(theme, |ui| {
            ui.overlay(Place::Fill)
                .center()
                .children_with_response(|ui| {
                    // A scrim under the fading panel would darken the paper mid-fade.
                    ui.column().absolute().inset(0).children(|ui| {
                        ui.canvas(win_w, win_h).pointer_events_none().paint(|p| {
                            let mut mask = Path::new();
                            mask.rounded_rect(Rect::new(0.0, 0.0, win_w, win_h), 0.0)
                                .rounded_rect(cutout, theme.radius_lg);
                            p.fill_path(&mask, FillRule::EvenOdd, scrim);
                        });
                    });
                    ui.row()
                        .size(width, height)
                        .bg_surface()
                        .border(1, theme.border)
                        .rounded_lg()
                        .overflow_hidden()
                        .opacity(shown)
                        .disabled(!open)
                        .children_with_response(|ui| self.settings_panel(ui, width))
                })
        });
        if open && (close || (backdrop.clicked() && !panel.hovered())) {
            self.close_settings(ui);
        }
    }

    fn settings_panel(&mut self, ui: &mut Ui<'_>, width: f32) -> bool {
        let first = ui.local_mut("settings-open", || true, std::mem::take);
        let compact = width < 500.0;
        let sidebar_width = if compact {
            0.0
        } else {
            (width - 360.0).clamp(140.0, NAV_W)
        };
        let padding = if width - sidebar_width < 380.0 {
            12.0
        } else {
            20.0
        };
        if !compact {
            self.settings_view.sidebar(ui, sidebar_width);
        }
        ui.column().fill().children(|ui| {
            let close = self.settings_header(ui, padding, compact);
            let section = self.settings_view.section;
            let query = self.settings_view.query.trim().to_owned();
            ui.key((section, &query), |ui| {
                let (_, body) = ui
                    .scroll()
                    .fill()
                    .scrollbar(Scrollbar::Auto)
                    .px(padding)
                    .pb(24)
                    .gap(GROUP_GAP)
                    .children_with_response(|ui| self.settings_content(ui, section, &query));
                if first && self.settings_view.scroll_offset > 0.0 {
                    ui.set_scroll_offset(&body, self.settings_view.scroll_offset);
                }
                self.settings_view.scroll_offset = ui.scroll_offset(&body);
                if self.settings_view.scroll_offset > 0.5 {
                    let border = ui.theme().border;
                    ui.row()
                        .absolute()
                        .top(HEADER_H - 1.0)
                        .left(0)
                        .right(0)
                        .h(1)
                        .bg(border)
                        .children(|_| {});
                }
            });
            close
        })
    }

    fn settings_header(&mut self, ui: &mut Ui<'_>, padding: f32, compact: bool) -> bool {
        let view = &mut self.settings_view;
        ui.row()
            .w_fill()
            .h(HEADER_H)
            .pl(padding)
            .pr(12)
            .gap(if compact { 8 } else { 4 })
            .children(|ui| {
                if compact {
                    let sections = Section::ALL.map(|section| (section, section.label()));
                    if ui
                        .select(&mut view.section, &sections)
                        .w(90)
                        .aria_label("设置分类")
                        .changed()
                    {
                        view.query.clear();
                    }
                    view.search(ui);
                } else {
                    let heading = if view.query.trim().is_empty() {
                        view.section.label()
                    } else {
                        "搜索结果"
                    };
                    ui.text(heading).text_size(19).font_semibold().truncate();
                    ui.spacer();
                }
                icon_control(ui, "关闭设置", IconName::Close).clicked()
            })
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
                &[Mode, FontFamily, FontSize, LineHeight, LineWidth, Subpixel],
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
        let thumb_h = (tile_w * 0.60).round().clamp(50., 78.);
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
                    ui.set_decorations(self.settings.system_title_bar);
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
                if self.shelf.is_none()
                    && self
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
            FontFamily => {
                if fonts::picker(ui, &mut self.settings.typography) {
                    self.request_reflow(crate::frame_log::Action::Reflow);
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
            Subpixel => {
                if let Some(mode) = choice(
                    ui,
                    item,
                    self.settings.subpixel_mode,
                    defaults.subpixel_mode,
                    &SubpixelMode::CHOICES,
                ) {
                    self.set_subpixel_mode(mode);
                }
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
    FontFamily,
    FontSize,
    LineHeight,
    LineWidth,
    Subpixel,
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
            Self::FontFamily => "字体",
            Self::FontSize => "字号",
            Self::LineHeight => "行距",
            Self::LineWidth => "限制行宽",
            Self::Subpixel => "文字抗锯齿",
            Self::MarginX => "左右页边距",
            Self::MarginY => "上下页边距",
        }
    }

    fn description(self) -> Option<&'static str> {
        match self {
            Self::Zoom => Some("同时缩放界面和正文"),
            Self::StatusBar => Some("显示页码、章节和阅读进度"),
            Self::Motion => None,
            Self::TitleBar => Some("使用系统窗口边框与按钮"),
            Self::Contents => Some("目录与正文并排时会重新分页"),
            Self::LineWidth => Some("每行约 42 个全角字，关闭后使用全宽"),
            Self::Subpixel => Some("LCD 模式建议在 100%–125% 缩放、像素一一对应时使用"),
            _ => None,
        }
    }

    fn matches(self, query: &str) -> bool {
        self.label().contains(query)
            || self.description().is_some_and(|hint| hint.contains(query))
            || match self {
                Self::Motion => "过渡动画".contains(query),
                Self::StatusBar => "滚动进度 总进度".contains(query),
                Self::Mode => ReadingMode::CHOICES
                    .iter()
                    .any(|(_, name)| name.contains(query)),
                Self::Contents => {
                    TocLayout::CHOICES
                        .iter()
                        .any(|(_, name)| name.contains(query))
                        || "不遮盖".contains(query)
                }
                Self::Subpixel => {
                    SubpixelMode::CHOICES
                        .iter()
                        .any(|(_, name)| name.contains(query))
                        || "次像素".contains(query)
                }
                Self::FontFamily => [
                    "系统默认",
                    "其他字体",
                    "后备字体",
                    "霞鹜文楷",
                    "Literata",
                    "JetBrains Mono",
                ]
                .iter()
                .any(|name| name.contains(query)),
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
        ("导入或打开 EPUB", if apple { "⌘O" } else { "Ctrl + O" }),
        ("新建窗口", if apple { "⌘N" } else { "Ctrl + N" }),
        ("搜索书架", if apple { "⌘K" } else { "Ctrl + K" }),
        ("从书架移除聚焦的书籍", "Delete"),
        ("搜索本书", if apple { "⌘F" } else { "Ctrl + F" }),
        ("添加书签", if apple { "⌘D" } else { "Ctrl + D" }),
        (
            "增大 / 减小 / 重置字号",
            if apple {
                "⌘= / ⌘- / ⌘0"
            } else {
                "Ctrl + = / - / 0"
            },
        ),
        ("打开设置", settings.as_str()),
        ("上一页", "← / ↑ / Page Up / Shift + Space"),
        ("下一页", "→ / ↓ / Page Down / Space"),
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
