//! Reader preferences are shared by books and kept separate from reading progress.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crossbeam_channel::{TryRecvError, bounded};

use sepia_core::{SubpixelMode, ThemeKind, TypographyConfig};
use sepia_layout::LayoutParams;
use sepia_storage::config;
use serde::{Deserialize, Serialize};

use super::SepiaApp;
use crate::presentation::ReadingMode;

pub(super) const ZOOM_LEVELS: [(u16, &str); 7] = [
    (80, "80%"),
    (90, "90%"),
    (100, "100%"),
    (110, "110%"),
    (120, "120%"),
    (125, "125%"),
    (150, "150%"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum TocLayout {
    #[default]
    Overlay,
    Reflow,
}

impl TocLayout {
    pub const CHOICES: [(Self, &'static str); 2] =
        [(Self::Overlay, "原位遮盖"), (Self::Reflow, "调整正文区域")];
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub typography: TypographyConfig,
    pub theme: ThemeKind,
    pub subpixel_mode: SubpixelMode,
    pub mode: ReadingMode,
    pub limit_line_width: bool,
    pub zoom_percent: u16,
    pub status_bar: bool,
    pub motion: bool,
    pub system_title_bar: bool,
    pub(super) toc_layout: TocLayout,
}

/// Bitmap width and text origin relative to the available pane, in device pixels.
pub(super) struct PageInsets {
    pub width: u32,
    pub x: f32,
    pub y: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            typography: TypographyConfig::system(),
            theme: ThemeKind::Sepia,
            subpixel_mode: SubpixelMode::Grayscale,
            mode: ReadingMode::default(),
            limit_line_width: true,
            zoom_percent: 100,
            status_bar: true,
            motion: true,
            system_title_bar: false,
            toc_layout: TocLayout::default(),
        }
    }
}

impl Settings {
    pub fn zoom(&self) -> f32 {
        f32::from(self.zoom_percent) / 100.0
    }

    // Limit the bitmap itself so resizing the surrounding paper needn't
    // reflow or rasterize an unchanged column. Match LayoutParams rounding.
    pub(super) fn page_width_limit(&self, available: u32, scale: f32) -> u32 {
        if !self.limit_line_width {
            return u32::MAX;
        }
        let columns = if self.mode.effective(available, scale) == ReadingMode::Spread {
            2
        } else {
            1
        };
        let margin = (self.typography.margin_x * scale).round() as u32;
        let text = (42.0 * self.typography.font_size * scale).round() as u32;
        columns * (text + 2 * margin)
    }

    fn page_margins(&self, toc_open: bool, viewport: (u32, u32), scale: f32) -> (f32, f32) {
        let text = &self.typography;
        let (mut x, mut y) = (text.margin_x, text.margin_y);
        // A fully fitting column has the same layout with or without the drawer.
        if toc_open
            && self.toc_layout == TocLayout::Reflow
            && viewport.0 < self.page_width_limit(viewport.0, scale)
        {
            // Leave room for eight ideographs and five lines where possible
            // in a narrow pane. Never change the user's saved margins.
            let fit = |extent: u32, body: f32| ((extent as f32 / scale - body) * 0.5).max(12.0);
            let line = text.font_size * text.line_height_ratio;
            x = x.min(fit(viewport.0, 8.0 * text.font_size));
            y = y.min(fit(viewport.1, 5.0 * line));
        }
        // Keep LayoutParams' minimum text area inside each column. Use the
        // same margins when positioning an old page and laying out a new one.
        let mode = self.mode.effective(viewport.0, scale);
        let max_margin = |size: u32| (size.saturating_sub(120) / 2) as f32 / scale.max(0.5);
        (
            x.min(max_margin(mode.column_width(viewport.0))),
            y.min(max_margin(viewport.1)),
        )
    }

    pub(super) fn page_params(
        &self,
        toc_open: bool,
        viewport: (u32, u32),
        scale: f32,
    ) -> LayoutParams {
        let mut text = self.typography.clone();
        (text.margin_x, text.margin_y) = self.page_margins(toc_open, viewport, scale);
        LayoutParams {
            viewport_width_px: viewport.0,
            viewport_height_px: viewport.1,
            scale_factor: scale,
            typography: text,
        }
    }

    pub(super) fn page_insets(
        &self,
        docked: bool,
        available: u32,
        height: u32,
        scale: f32,
    ) -> PageInsets {
        let width = available.min(self.page_width_limit(available, scale));
        let (x, y) = self.page_margins(docked, (width, height), scale);
        let inset = (available - width) / 2;
        PageInsets {
            width,
            x: (x * scale).round() + inset as f32,
            y: (y * scale).round(),
        }
    }

    fn read(path: &Path) -> io::Result<Self> {
        let mut settings: Self = match config::read(path) {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::read(path.with_file_name("settings.json")) {
                    Ok(bytes) => serde_json::from_slice(&bytes)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        if !settings.typography.font_size.is_finite()
            || !settings.typography.line_height_ratio.is_finite()
            || !settings.typography.margin_x.is_finite()
            || !settings.typography.margin_y.is_finite()
            || !settings.typography.paragraph_spacing.is_finite()
            || !settings.typography.first_line_indent_em.is_finite()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-finite setting",
            ));
        }
        if !ZOOM_LEVELS
            .iter()
            .any(|&(pct, _)| pct == settings.zoom_percent)
        {
            settings.zoom_percent = 100;
        }
        let t = &mut settings.typography;
        // Older versions wrote the bundled defaults even when the user
        // only changed a margin. Preserve custom families and code fonts.
        if t.same_fonts(&TypographyConfig::default()) {
            t.latin_font.clear();
            t.cjk_font.clear();
        }
        t.font_size = t.font_size.clamp(12.0, 36.0).round();
        t.line_height_ratio = t.line_height_ratio.clamp(1.2, 2.2);
        t.margin_x = t.margin_x.clamp(16.0, 160.0);
        t.margin_y = t.margin_y.clamp(16.0, 100.0);
        Ok(settings)
    }
}

#[derive(Clone)]
pub(super) struct SettingsFile {
    path: PathBuf,
    // Only the serial book worker takes this lock. Consecutive dismissals
    // and the exit barrier must all merge from the last successful write.
    saved: Arc<Mutex<Settings>>,
}

impl SettingsFile {
    pub(super) fn save(&self, settings: &Settings) -> io::Result<()> {
        let mut saved = self.saved.lock().unwrap();
        if *saved != *settings {
            config::save(&self.path, &*saved, settings)?;
            *saved = settings.clone();
        }
        Ok(())
    }
}

impl SepiaApp {
    pub(super) fn load_settings(&mut self, path: PathBuf) {
        match Settings::read(&path) {
            Ok(saved) => {
                self.settings = saved.clone();
                self.settings_file = Some(SettingsFile {
                    path,
                    saved: Arc::new(Mutex::new(saved)),
                });
            }
            Err(_) => {
                // Don't overwrite an unreadable file with the defaults.
                self.notice = Some("无法读取设置，本次使用默认设置");
            }
        }
    }

    // Only on dismissal or exit, never on the hot path of a slider drag.
    pub(super) fn save_settings(&mut self) {
        let Some(file) = self.settings_file.clone() else {
            return;
        };
        let settings = self.settings.clone();
        let waker = self.waker.clone();
        let (reply, result) = bounded(1);
        self.settings_result = Some(result);
        self.scheduler.interactive(move || {
            let saved = file.save(&settings).is_ok();
            if reply.send(saved).is_ok()
                && !saved
                && let Some(waker) = waker
            {
                waker.wake();
            }
        });
    }

    pub(super) fn poll_settings(&mut self) {
        let Some(receiver) = &self.settings_result else {
            return;
        };
        match receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(true) => {}
            Ok(false) | Err(TryRecvError::Disconnected) => {
                self.notice = Some("设置未能保存到本地");
            }
        }
        self.settings_result = None;
    }
}
