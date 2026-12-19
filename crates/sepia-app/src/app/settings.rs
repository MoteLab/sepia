//! Reader preferences are shared by books and kept separate from reading progress.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sepia_core::{ThemeKind, TypographyConfig};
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
    pub mode: ReadingMode,
    pub zoom_percent: u16,
    pub status_bar: bool,
    pub motion: bool,
    pub system_title_bar: bool,
    pub(super) toc_layout: TocLayout,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            typography: TypographyConfig::default(),
            theme: ThemeKind::Sepia,
            mode: ReadingMode::default(),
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

    pub(super) fn page_typography(
        &self,
        toc_open: bool,
        viewport: (u32, u32),
        scale: f32,
    ) -> TypographyConfig {
        let mut text = self.typography.clone();
        if toc_open && self.toc_layout == TocLayout::Reflow {
            // Leave room for eight ideographs and five lines where possible
            // in a narrow pane. Never change the user's saved margins.
            let fit = |extent: u32, body: f32| ((extent as f32 / scale - body) * 0.5).max(12.0);
            let line = text.font_size * text.line_height_ratio;
            text.margin_x = text.margin_x.min(fit(viewport.0, 8.0 * text.font_size));
            text.margin_y = text.margin_y.min(fit(viewport.1, 5.0 * line));
        }
        text
    }

    fn read(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut settings: Self = serde_json::from_slice(&bytes)?;
        if !ZOOM_LEVELS
            .iter()
            .any(|&(pct, _)| pct == settings.zoom_percent)
        {
            settings.zoom_percent = 100;
        }
        let t = &mut settings.typography;
        t.font_size = t.font_size.clamp(12.0, 36.0).round();
        t.line_height_ratio = t.line_height_ratio.clamp(1.2, 2.2);
        t.margin_x = t.margin_x.clamp(16.0, 160.0);
        t.margin_y = t.margin_y.clamp(16.0, 100.0);
        Ok(settings)
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist(path)?;
        Ok(())
    }
}

pub(super) struct SettingsFile {
    path: PathBuf,
    saved: Settings,
}

impl SepiaApp {
    pub(super) fn load_settings(&mut self, path: PathBuf) {
        match Settings::read(&path) {
            Ok(saved) => {
                self.settings = saved.clone();
                self.settings_file = Some(SettingsFile { path, saved });
            }
            Err(_) => {
                // Don't overwrite an unreadable file with the defaults.
                self.notice = Some("无法读取设置，本次使用默认设置");
            }
        }
    }

    // Only on dismissal or exit, never on the hot path of a slider drag.
    pub(super) fn save_settings(&mut self) {
        if let Some(file) = &mut self.settings_file
            && file.saved != self.settings
        {
            if self.settings.write(&file.path).is_ok() {
                file.saved = self.settings.clone();
            } else {
                self.notice = Some("设置未能保存到本地");
            }
        }
    }
}
