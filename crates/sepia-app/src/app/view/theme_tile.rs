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
            preview(p, outer.inset(3.0, 3.0), kind);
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

// Show type in the actual paper and ink colors at the current display scale.
fn preview(p: &mut Painter<'_>, area: Rect, kind: ThemeKind) {
    let palette = kind.palette();
    let paper = rgba_to_color(palette.bg);
    let ink = rgba_to_color(palette.fg);
    let accent = rgba_to_color(palette.accent);
    p.rounded(area, 6., paper);
    let mut outline = Path::new();
    outline.rounded_rect(area.inset(0.5, 0.5), 5.5);
    p.stroke_path(&outline, StrokeStyle::new(1.), paper.mix(ink, 0.18));
    let size = (area.w * 0.25).min(area.h * 0.42).clamp(14., 28.);
    let font = Font::ui(size);
    let sample = if area.w > 76. { "文 Aa" } else { "Aa" };
    let x = area.x + (area.w - p.measure(font, sample)) * 0.5;
    let y = area.y + (area.h - size * 1.6) * 0.5;
    p.text(font, (x, y), sample, ink);
    p.rounded(
        Rect::new(area.x + area.w * 0.5 - 10., area.y + area.h * 0.78, 20., 2.),
        1.,
        accent,
    );
}
