use std::rc::Rc;

use cpui::{Align, Font, Scrollbar, Ui};
use sepia_core::TypographyConfig;

use super::Setting;
use super::controls::{choice_trigger, control_row, menu_choice};

const COMMON: &[&str] = &[
    "Microsoft YaHei",
    "Segoe UI",
    "PingFang SC",
    "Noto Sans CJK SC",
    "LXGW WenKai GB Screen",
    "Literata",
];

fn label(family: &str) -> &str {
    match family {
        "" => "系统默认",
        "LXGW WenKai GB Screen" => "霞鹜文楷",
        _ => family,
    }
}

// Leave room for the reset control, even with long installed family names.
fn shortened(ui: &mut Ui<'_>, title: &str, width: f32) -> String {
    let font = Font::ui(ui.theme().font_size);
    let fonts = ui.font_system();
    if fonts.measure(font, title) <= width {
        return title.to_owned();
    }
    let width = width - fonts.measure(font, "…");
    let mut end = 0;
    for (offset, c) in title.char_indices() {
        let next = offset + c.len_utf8();
        if fonts.measure(font, &title[..next]) > width {
            break;
        }
        end = next;
    }
    format!("{}…", &title[..end])
}

pub(super) fn picker(ui: &mut Ui<'_>, fonts: &mut TypographyConfig) -> bool {
    let primary = if fonts.cjk_font.is_empty() {
        fonts.latin_font.as_str()
    } else {
        fonts.cjk_font.as_str()
    };
    let fallback = &fonts.fallback_fonts;
    let custom = !primary.is_empty() || !fallback.is_empty();
    let max_width = (ui.available_width() - 172.0).clamp(90.0, 260.0);
    let mut select = None;
    let mut toggle = None;
    control_row(ui, Setting::FontFamily, custom, |ui, reset| {
        if reset {
            select = Some(String::new());
        }
        let mut title = shortened(ui, label(primary), max_width);
        if !fallback.is_empty() {
            title.push_str(&format!(" +{}", fallback.len()));
        }
        let trigger = choice_trigger(ui, Setting::FontFamily, &title);
        if !fallback.is_empty() {
            let ordered = fallback
                .iter()
                .map(|name| label(name))
                .collect::<Vec<_>>()
                .join(" → ");
            ui.tooltip_with(&trigger, ordered);
        }
        ui.dropdown_menu(&trigger).align(Align::End).children(|ui| {
            let names = ui.local("font-families", || {
                let mut names = sepia_layout::available_font_families();
                // Allow removing a fallback even after it was uninstalled.
                for name in fallback {
                    if !names.contains(name) {
                        names.push(name.clone());
                    }
                }
                Rc::new(names)
            });
            if menu_choice(ui, label(""), !custom) {
                select = Some(String::new());
            }
            ui.menu_separator();
            for &family in COMMON {
                if names.iter().any(|name| name == family)
                    && menu_choice(ui, label(family), primary == family)
                {
                    select = Some(family.to_owned());
                }
            }
            ui.menu_separator();
            ui.submenu("其他字体").children(|ui| {
                font_list(ui, |ui| {
                    for name in names.iter().filter(|name| !COMMON.contains(&name.as_str())) {
                        if menu_choice(ui, label(name), primary == name) {
                            select = Some(name.clone());
                        }
                    }
                });
            });
            ui.submenu("后备字体")
                .disabled(primary.is_empty())
                .children(|ui| {
                    font_list(ui, |ui| {
                        for name in fallback.iter().chain(
                            names
                                .iter()
                                .filter(|name| *name != primary && !fallback.contains(name)),
                        ) {
                            let text = if let Some(order) =
                                fallback.iter().position(|entry| entry == name)
                            {
                                format!("{}. {}", order + 1, label(name))
                            } else {
                                label(name).into()
                            };
                            if ui
                                .menu_item(text)
                                .aria_label(format_args!("后备字体 {}", label(name)))
                                .checked(fallback.contains(name))
                                .clicked()
                            {
                                toggle = Some(name.clone());
                            }
                        }
                    });
                });
        });
    });
    if let Some(name) = select {
        if name == fonts.cjk_font
            && name == fonts.latin_font
            && (!name.is_empty() || fallback.is_empty())
        {
            return false;
        }
        if name.is_empty() {
            fonts.fallback_fonts.clear();
        } else {
            fonts.fallback_fonts.retain(|family| family != &name);
        }
        fonts.latin_font.clone_from(&name);
        fonts.cjk_font = name;
        true
    } else if let Some(name) = toggle {
        if let Some(i) = fallback.iter().position(|family| family == &name) {
            fonts.fallback_fonts.remove(i);
        } else {
            fonts.fallback_fonts.push(name);
        }
        true
    } else {
        false
    }
}

fn font_list(ui: &mut Ui<'_>, rows: impl FnOnce(&mut Ui<'_>)) {
    let (width, height) = ui.window_size();
    ui.scroll()
        .w((width - 232.0).clamp(184.0, 260.0))
        .max_h((height - 36.0).min(360.0))
        .scrollbar(Scrollbar::Auto)
        .scrollbar_gutter()
        .gap(0)
        .children(rows);
}
