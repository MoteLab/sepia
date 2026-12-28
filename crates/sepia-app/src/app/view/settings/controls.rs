use cpui::{Align, Font, IconName, Theme, Ui};

use super::{GROUP_INSET, HEADING_H, Setting, control_text};

const GLYPH_PAD: f32 = 8.0;

pub(super) fn group(ui: &mut Ui<'_>, heading: &str, contents: impl FnOnce(&mut Ui<'_>)) {
    let theme = ui.theme();
    let panel = theme.secondary;
    let padding = if ui.available_width() < 320.0 {
        8.0
    } else {
        GROUP_INSET
    };
    ui.column().w_fill().children(|ui| {
        ui.row().w_fill().h(HEADING_H).children(|ui| {
            ui.text(heading).text_sm().muted();
        });
        ui.column()
            .w_fill()
            .px(padding)
            .bg(panel)
            .rounded_lg()
            .children(|ui| {
                let flat = Theme {
                    surface: panel,
                    ..theme
                };
                ui.with_theme(flat, contents);
            });
    });
}

pub(super) fn reset_button(ui: &mut Ui<'_>, label: &str) -> bool {
    let theme = ui.theme();
    let text = if ui.available_width() < 136.0 * theme.text_scale {
        "重置"
    } else {
        "恢复默认"
    };
    ui.with_theme(
        Theme {
            control_height: theme.control_height_sm,
            ..theme
        },
        |ui| {
            ui.button(text)
                .link()
                .aria_label(format_args!("恢复默认{label}"))
                .clicked()
        },
    )
}

fn edit_row<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    setting: Setting,
    current: T,
    default: T,
    control: impl FnOnce(&mut Ui<'_>, &mut T),
) -> Option<T> {
    control_row(ui, setting, current != default, |ui, reset| {
        let mut value = if reset { default } else { current };
        control(ui, &mut value);
        (value != current).then_some(value)
    })
}

pub(super) fn control_row<R>(
    ui: &mut Ui<'_>,
    setting: Setting,
    modified: bool,
    control: impl FnOnce(&mut Ui<'_>, bool) -> R,
) -> R {
    let description = setting.description();
    let row_height = if description.is_some() { 54 } else { 40 };
    // The group draws the 1px separator between rows.
    ui.row()
        .w_fill()
        .min_h(row_height - 1)
        .gap(8)
        .children(|ui| {
            let reset = ui.column().w_fill().py(5).children(|ui| {
                let label = setting.label();
                let reset = ui.row().w_fill().min_h(24).gap(8).children(|ui| {
                    ui.text(label).truncate();
                    modified && reset_button(ui, label)
                });
                if let Some(description) = description {
                    ui.text(description)
                        .w_fill()
                        .line_height(18)
                        .line_clamp(3)
                        .text_sm()
                        .muted();
                }
                reset
            });
            // A focused number field keeps its edit buffer until it loses focus.
            if reset {
                ui.clear_focus();
            }
            control(ui, reset)
        })
}

pub(super) fn toggle(ui: &mut Ui<'_>, setting: Setting, value: &mut bool, default: bool) -> bool {
    let changed = edit_row(ui, setting, *value, default, |ui, field| {
        // Keep the switch's built-in focus, keyboard and motion handling, with a
        // 32 × 18 track. The empty built-in label reserves an 8px gap.
        ui.row().size(32, 32).scale(0.9).children(|ui| {
            ui.switch(field, "").min_h(34).aria_label(setting.label());
        });
    });
    if let Some(next) = changed {
        *value = next;
    }
    changed.is_some()
}

pub(super) fn choice_trigger(ui: &mut Ui<'_>, setting: Setting, selected: &str) -> cpui::Response {
    let theme = ui.theme();
    let button = Theme {
        foreground: control_text(theme),
        spacing: 5.0,
        ..theme
    };
    ui.with_theme(button, |ui| {
        ui.button(selected)
            .icon_end(IconName::ChevronUpDown)
            .ghost()
            .offset(GLYPH_PAD, 0)
            .aria_label(setting.label())
            .aria_description(selected)
            .response()
    })
}

pub(super) fn menu_choice(ui: &mut Ui<'_>, name: &str, selected: bool) -> bool {
    ui.menu_item(name)
        .when(selected, |item| {
            item.icon(IconName::Check).aria_description("当前选项")
        })
        .clicked()
}

pub(super) fn choice<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    setting: Setting,
    value: T,
    default: T,
    choices: &[(T, &str)],
) -> Option<T> {
    edit_row(ui, setting, value, default, |ui, field| {
        let selected = choices
            .iter()
            .find(|(v, _)| v == field)
            .map_or("", |(_, label)| *label);
        let trigger = choice_trigger(ui, setting, selected);
        ui.dropdown_menu(&trigger).align(Align::End).children(|ui| {
            for &(key, name) in choices {
                if menu_choice(ui, name, *field == key) {
                    *field = key;
                }
            }
        });
    })
}

pub(super) fn number(
    ui: &mut Ui<'_>,
    setting: Setting,
    value: f32,
    default: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
) -> Option<f32> {
    edit_row(ui, setting, value, default, |ui, field| {
        let theme = ui.theme();
        let decimals = if step.fract() == 0.0 { 0 } else { 2 };
        let digits = format!("{field:.decimals$}");
        let text_width = ui.font_system().measure(Font::ui(theme.font_size), &digits);
        // CPUI's two half-gaps and two 1.25× text insets share the spare
        // width. This centers the value without moving the − / + buttons.
        let value_width = 36.0 * theme.text_scale;
        let spacing = ((value_width - text_width - 2.0) / 3.5).max(0.0);
        let flat = Theme {
            border: theme.surface,
            spacing,
            ..theme
        };
        ui.row().offset(GLYPH_PAD, 0).children(|ui| {
            ui.with_theme(flat, |ui| {
                ui.number_input(field, range)
                    .step(step)
                    .steppers_around()
                    .w(value_width - spacing)
                    .aria_label(setting.label());
            });
        });
    })
}
