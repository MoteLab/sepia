//! CPUI chooses decorations at creation time. A replacement pair shares
//! the reader session, rendered page and settings with the original windows.
use cpui::{AppControl, Bitmap, Locale, Options, Rect, Ui, Window};

use sepia_storage::config;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::LazyLock;

use super::SepiaApp;
use super::view::{DEFAULT_SIZE, MIN_SIZE, fit_initial_window};

pub(super) const TITLE: &str = concat!("Sepia v", env!("CARGO_PKG_VERSION"));
const SETTINGS_SIZE: (f32, f32) = (800.0, 560.0);
const SETTINGS_MIN: (f32, f32) = (560.0, 420.0);

pub(super) fn app_options(title: impl Into<String>) -> Options {
    static ICON: LazyLock<Bitmap> = LazyLock::new(|| {
        Bitmap::from_png(include_bytes!(concat!(env!("OUT_DIR"), "/window.png")))
            .expect("valid embedded Sepia icon")
    });
    Options::new(title).icon(ICON.clone())
}

#[derive(Clone, Copy)]
struct Pair {
    reader: Window,
    settings: Window,
}

impl Default for Pair {
    fn default() -> Self {
        Self {
            reader: Window::MAIN,
            settings: Window::named("settings"),
        }
    }
}

impl Pair {
    fn alternate(self) -> Self {
        if self.reader == Window::MAIN {
            Self {
                reader: Window::named("reader"),
                settings: Window::named("settings-alt"),
            }
        } else {
            Self::default()
        }
    }
}

#[derive(Default)]
pub(super) struct Windows {
    current: Pair,
    replacing: Option<Pair>,
    reader: Placement,
    settings: Placement,
    saved: Option<(PathBuf, WindowState)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct WindowState {
    width: f32,
    height: f32,
    maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: DEFAULT_SIZE.0,
            height: DEFAULT_SIZE.1,
            maximized: false,
        }
    }
}

#[derive(Default)]
struct Placement {
    size: Option<(f32, f32)>,
    position: Option<(f32, f32)>,
    maximized: bool,
}

impl Placement {
    fn observe(&mut self, ui: &mut Ui<'_>) {
        // Some X11 window managers ignore the flag until a window is mapped.
        // CPUI applies this request after showing the window.
        let first = ui.local_mut("initial-placement", || true, std::mem::take);
        if first && self.maximized && !ui.window_maximized() {
            ui.set_window_maximized(true);
            return;
        }
        self.maximized = ui.window_maximized();
        if !self.maximized {
            // Zoom affects the contents, not the native window coordinates.
            let (w, h) = ui.window_size();
            self.size = Some((w * ui.zoom(), h * ui.zoom()));
            self.position = ui.window_position();
        }
    }

    fn options(&self, options: Options, default: (f32, f32)) -> Options {
        let (w, h) = self.size.unwrap_or(default);
        let options = options.size(w, h).maximized(self.maximized);
        match self.position {
            Some((x, y)) => options.position(x, y),
            None => options.centered(),
        }
    }
}

impl Windows {
    pub fn load(&mut self, path: PathBuf) -> std::io::Result<()> {
        let state: WindowState = match config::read(&path) {
            Ok(state) => state,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => WindowState::default(),
            Err(e) => return Err(e),
        };
        if !state.width.is_finite() || !state.height.is_finite() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid window dimensions",
            ));
        }
        self.reader.size = Some((
            state.width.clamp(MIN_SIZE.0, 16384.),
            state.height.clamp(MIN_SIZE.1, 16384.),
        ));
        self.reader.maximized = state.maximized;
        self.saved = Some((path, state));
        Ok(())
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        if let Some((path, saved)) = &mut self.saved
            && let Some((width, height)) = self.reader.size
        {
            let state = WindowState {
                width,
                height,
                maximized: self.reader.maximized,
            };
            if state != *saved {
                config::save(path, saved, &state)?;
                *saved = state;
            }
        }
        Ok(())
    }

    pub fn is_settings(&self, window: Window) -> bool {
        window == self.current.settings
            || self.replacing.is_some_and(|pair| window == pair.settings)
    }

    pub fn observe(&mut self, ui: &mut Ui<'_>) {
        if self.is_settings(ui.window()) {
            self.settings.observe(ui);
        } else {
            if self.reader.position.is_none() && !self.reader.maximized {
                fit_initial_window(ui, self.reader.size.unwrap_or(DEFAULT_SIZE));
            }
            self.reader.observe(ui);
        }
    }

    pub fn reader(&self) -> Window {
        self.current.reader
    }
}

impl SepiaApp {
    pub(super) fn window_title(&self) -> String {
        if self.shelf.is_some() {
            format!("书架 — {TITLE}")
        } else if self.is_sample_mode {
            format!("{TITLE} — 轻量桌面 EPUB 阅读器")
        } else {
            format!("{} — {TITLE}", self.active_entry().book.metadata().title)
        }
    }

    pub(super) fn window_options(&self) -> Options {
        let options = app_options(self.window_title())
            .min_size(MIN_SIZE.0, MIN_SIZE.1)
            .locale(Locale::zh_cn())
            .zoom(self.settings.zoom())
            .decorations(self.settings.system_title_bar);
        self.windows.reader.options(options, DEFAULT_SIZE)
    }

    fn settings_options(&self) -> Options {
        let zoom = self.settings.zoom();
        let options = app_options("设置 — Sepia")
            .min_size(SETTINGS_MIN.0, SETTINGS_MIN.1)
            .decorations(self.settings.system_title_bar);
        self.windows
            .settings
            .options(options, (SETTINGS_SIZE.0 * zoom, SETTINGS_SIZE.1 * zoom))
    }

    pub(super) fn open_settings(&mut self, ui: &mut Ui<'_>) {
        let mut options = self.settings_options();
        // A previously used display may have been disconnected. Restore the
        // old position only if part of the title bar can still be grabbed.
        let reachable = options.position.is_some_and(|(x, y)| {
            let title = Rect::new(x, y, options.size.0, 40.0);
            ui.monitors().iter().any(|screen| {
                let visible = screen.work_area.intersect(title);
                visible.w >= 80.0 && visible.h >= 20.0
            })
        });
        if !reachable {
            options = options.centered();
            if let Some(screen) = ui.window_monitor() {
                let area = screen.work_area;
                let w = options.size.0.min(area.w - 32.0).max(SETTINGS_MIN.0);
                let h = options.size.1.min(area.h - 64.0).max(SETTINGS_MIN.1);
                options = options.size(w, h);
                if let Some((x, y)) = ui.window_position() {
                    let (pw, ph) = ui.window_size();
                    let left = x + (pw * ui.zoom() - w) / 2.0;
                    let top = y + (ph * ui.zoom() - h) / 2.0;
                    options = options.position(
                        left.clamp(area.x, (area.right() - w).max(area.x)),
                        top.clamp(area.y, (area.bottom() - h).max(area.y)),
                    );
                }
            }
        }
        ui.open_window(self.windows.current.settings, options);
    }

    pub(super) fn change_title_bar(&mut self, ui: &mut Ui<'_>) {
        let next = self.windows.current.alternate();
        self.windows.replacing = Some(next);
        ui.open_window(next.reader, self.window_options());
        ui.open_window(next.settings, self.settings_options());
        ui.waker().wake();
    }

    pub(super) fn finish_window_change(&mut self, app: &mut AppControl<'_>) {
        let Some(next) = self.windows.replacing.take() else {
            return;
        };
        let unused =
            if app.windows().contains(&next.reader) && app.windows().contains(&next.settings) {
                std::mem::replace(&mut self.windows.current, next)
            } else {
                self.settings.system_title_bar = !self.settings.system_title_bar;
                self.notice = Some("无法切换标题栏，已保留原窗口");
                next
            };
        // Only discard superseded surfaces. User closes go through request_close.
        app.close_window(unused.settings);
        app.close_window(unused.reader);
    }
}
