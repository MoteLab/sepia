use cpui::{Font, Key, Painter, Path, Rect, Sizing, StrokeStyle, Ui, accesskit::Role};
use sepia_core::ThemeKind;

use super::rgba_to_color;

pub(super) fn theme_tile(ui: &mut Ui<'_>, kind: ThemeKind, selected: bool, height: f32) -> bool {
    let theme = ui.theme();
    let font = Font::ui(theme.font_size_sm);
    let metrics = ui.font_system().metrics(font);
    let line = metrics.ascent + metrics.descent;
    let label_h = (line + 6.0).max(24.0);
    let label = kind.label();
    let tile = ui
        .canvas(Sizing::FILL, height + label_h + 6.0)
        .rounded(8)
        .keys(&[Key::Space, Key::Enter])
        .aria_role(Role::Button)
        .aria_label(label)
        .aria_description(if selected {
            "当前阅读主题"
        } else {
            "切换阅读主题"
        })
        .paint(|p| {
            let (w, h) = p.size();
            if w < 32.0 || h < label_h + 10.0 {
                return;
            }
            let outer = Rect::new(0.0, 0.0, w, h - label_h);
            if selected || p.response().hovered() {
                let ring = if selected {
                    theme.accent
                } else {
                    theme.muted_foreground
                };
                // A filled accent layer would flash through the fading preview.
                let mut outline = Path::new();
                outline.rounded_rect(outer.inset(1.0, 1.0), 8.0);
                p.stroke_path(&outline, StrokeStyle::new(2.0), ring);
            }
            mini_reader(p, outer.inset(3.0, 3.0), kind);
            let x = (w - p.measure(font, label)) / 2.0;
            let y = outer.bottom() + (label_h - line) / 2.0 - 1.0;
            let color = if selected {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            p.text(font, (x, y), label, color);
        });
    tile.clicked() || ui.key_pressed_on(&tile, Key::Enter) || ui.key_pressed_on(&tile, Key::Space)
}

// A miniature contents list and reading page, drawn with the actual book palette.
fn mini_reader(p: &mut Painter<'_>, area: Rect, kind: ThemeKind) {
    let palette = kind.palette();
    let paper = rgba_to_color(palette.bg);
    let bar = rgba_to_color(palette.bar);
    let muted = rgba_to_color(palette.muted);
    let ink = rgba_to_color(palette.fg);
    let accent = rgba_to_color(palette.accent);
    let s = area.h / 64.0;
    let rect =
        |x: f32, y: f32, w: f32, h: f32| Rect::new(area.x + x * s, area.y + y * s, w * s, h * s);
    p.rounded(area, 6.0, bar);
    let mut outline = Path::new();
    outline.rounded_rect(area.inset(0.5, 0.5), 5.5);
    p.stroke_path(&outline, StrokeStyle::new(1.0), bar.mix(muted, 0.20));
    for x in [5.0, 9.5, 14.0] {
        p.rounded(rect(x, 3.0, 2.4, 2.4), 1.2 * s, muted.alpha(0.4));
    }
    let width = area.w / s;
    p.rounded(rect(4.0, 8.0, 28.0, 52.0), 3.0 * s, paper);
    p.rounded(rect(36.0, 8.0, width - 40.0, 52.0), 3.0 * s, paper);
    p.rounded(rect(6.0, 23.0, 24.0, 6.0), 1.5 * s, paper.mix(accent, 0.15));
    for (i, len) in [12.0, 16.0, 13.0, 17.0, 11.0, 14.0].into_iter().enumerate() {
        let color = if i == 2 { accent } else { muted };
        let x = if i == 0 { 8.0 } else { 11.0 };
        p.rounded(rect(x, 13.0 + i as f32 * 6.0, len, 2.0), s, color);
    }
    let text_width = width - 51.0;
    p.rounded(rect(42.0, 14.0, text_width * 0.47, 2.6), 1.3 * s, accent);
    for (y, start, end) in [
        (22.0, 0.12, 1.0),
        (28.0, 0.0, 1.0),
        (34.0, 0.0, 0.58),
        (43.0, 0.12, 1.0),
        (49.0, 0.0, 0.78),
    ] {
        p.rounded(
            rect(
                42.0 + start * text_width,
                y,
                (end - start) * text_width,
                1.8,
            ),
            s,
            ink,
        );
    }
}
