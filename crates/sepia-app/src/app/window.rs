//! CPUI chooses decorations at creation time. Keep the session, page and
//! settings panel in place while replacing the native window.
use cpui::{AppControl, Bitmap, Locale, Options, Ui, Window};

use sepia_storage::config;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::LazyLock;

use super::SepiaApp;
use super::view::{DEFAULT_SIZE, MIN_SIZE, fit_initial_window};

pub(super) const TITLE: &str = concat!("Sepia v", env!("CARGO_PKG_VERSION"));

pub(super) fn app_icon() -> &'static Bitmap {
    static ICON: LazyLock<Bitmap> = LazyLock::new(|| {
        Bitmap::from_png(include_bytes!(concat!(env!("OUT_DIR"), "/window.png")))
            .expect("valid embedded Sepia icon")
    });
    &ICON
}

pub(super) fn app_options(title: impl Into<String>) -> Options {
    Options::new(title).icon(app_icon().clone())
}

pub(super) struct Windows {
    current: Window,
    replacing: Option<Window>,
    reader: Placement,
    saved: Option<(PathBuf, WindowState)>,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            current: Window::MAIN,
            replacing: None,
            reader: Placement::default(),
            saved: None,
        }
    }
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
            // Ignore collapsed/minimized client rects (e.g. Windows WS_MINIMIZE 0x0).
            let (w, h) = ui.window_size();
            let (native_w, native_h) = (w * ui.zoom(), h * ui.zoom());
            if native_w >= MIN_SIZE.0 * 0.5 && native_h >= MIN_SIZE.1 * 0.5 {
                self.size = Some((native_w, native_h));
                self.position = ui.window_position();
            }
        }
    }

    fn options(&self, options: Options) -> Options {
        let (w, h) = self.size.unwrap_or(DEFAULT_SIZE);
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

    pub fn observe(&mut self, ui: &mut Ui<'_>) {
        if self.reader.position.is_none() && !self.reader.maximized {
            fit_initial_window(ui, self.reader.size.unwrap_or(DEFAULT_SIZE));
        }
        self.reader.observe(ui);
    }

    pub fn reader(&self) -> Window {
        self.current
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
        self.windows.reader.options(options)
    }

    pub(super) fn change_title_bar(&mut self, ui: &mut Ui<'_>) {
        let next = if self.windows.current == Window::MAIN {
            Window::named("reader")
        } else {
            Window::MAIN
        };
        self.windows.replacing = Some(next);
        ui.open_window(next, self.window_options());
        ui.waker().wake();
    }

    pub(super) fn finish_window_change(&mut self, app: &mut AppControl<'_>) {
        let Some(next) = self.windows.replacing.take() else {
            return;
        };
        if app.windows().contains(&next) {
            let previous = std::mem::replace(&mut self.windows.current, next);
            app.close_window(previous);
        } else {
            self.settings.system_title_bar = !self.settings.system_title_bar;
            self.notice = Some("无法切换标题栏，已保留原窗口");
        }
    }
}
