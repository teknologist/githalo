use std::cell::Cell;
use std::rc::Rc;

use githalo::i18n::{is_zh, tr};
use githalo::theme::{
    self as app_theme, ACCENT_PRESETS, AccentColor, best_contrast_fg, format_hex_rgb, hsv_to_rgb,
    parse_hex_rgb, rgb_to_hsv,
};
use gpui::{
    Bounds, ColorSpace, Context, Corners, DispatchPhase, Div, Edges, Entity, FontWeight, Hsla,
    MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Role, Stateful, Window, canvas,
    div, fill, linear_color_stop, linear_gradient, point, prelude::*, px, quad, rgb, rgba, size,
};

use super::components::{command_button, dot, theme, tooltip};
use super::history::mono_font;
use super::{DesktopView, TextField, text_field};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DragTarget {
    SvPlane,
    HueBar,
}

pub(super) struct AccentPickerState {
    pub(super) expanded: bool,
    hue: f32,
    sat: f32,
    val: f32,
    hex_input: Entity<TextField>,
    last_synced_hex: String,
    dragging: Rc<Cell<Option<DragTarget>>>,
    sv_bounds: Rc<Cell<Bounds<Pixels>>>,
    hue_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl AccentPickerState {
    pub(super) fn new(
        initial: AccentColor,
        window: &mut Window,
        cx: &mut Context<DesktopView>,
    ) -> Self {
        let seed_rgb = initial.display_rgb(app_theme::current_theme());
        let (hue, sat, val) = rgb_to_hsv(seed_rgb);
        let initial_hex = format_hex_rgb(seed_rgb);
        let hex_input = cx.new(|cx| TextField::new("#RRGGBB", initial_hex.clone(), false, cx));
        cx.subscribe_in(
            &hex_input,
            window,
            |view, field, _: &text_field::Changed, window, cx| {
                let raw = field.read(cx).text().trim().to_owned();
                if raw.eq_ignore_ascii_case(&view.accent_picker.last_synced_hex) {
                    return;
                }
                view.accent_picker.last_synced_hex = raw.clone();
                if let Some(parsed) = parse_hex_rgb(&raw) {
                    let (h, s, v) = rgb_to_hsv(parsed);
                    if s > 1e-4 {
                        view.accent_picker.hue = h;
                    }
                    view.accent_picker.sat = s;
                    view.accent_picker.val = v;
                    view.set_accent_color(AccentColor::custom(parsed), true, false, window, cx);
                }
            },
        )
        .detach();

        Self {
            expanded: false,
            hue,
            sat,
            val,
            hex_input,
            last_synced_hex: initial_hex,
            dragging: Rc::new(Cell::new(None)),
            sv_bounds: Rc::new(Cell::new(Bounds::default())),
            hue_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }

    pub(super) fn sync_from_accent(&mut self, accent: AccentColor, cx: &mut Context<DesktopView>) {
        let rgb_val = accent.display_rgb(app_theme::current_theme());
        let (h, s, v) = rgb_to_hsv(rgb_val);
        if s > 1e-4 {
            self.hue = h;
        }
        self.sat = s;
        self.val = v;
        self.sync_hex_field(rgb_val, cx);
    }

    pub(super) fn sync_hex_field(&mut self, rgb_val: u32, cx: &mut Context<DesktopView>) {
        let formatted = format_hex_rgb(rgb_val);
        self.last_synced_hex = formatted.clone();
        if self
            .hex_input
            .read(cx)
            .text()
            .eq_ignore_ascii_case(&formatted)
        {
            return;
        }
        self.hex_input
            .update(cx, |field, cx| field.set_text(formatted, cx));
    }

    fn current_hsv_rgb(&self) -> u32 {
        hsv_to_rgb(self.hue, self.sat, self.val)
    }

    fn set_sv(&mut self, sat: f32, val: f32) -> u32 {
        self.sat = sat.clamp(0.0, 1.0);
        self.val = val.clamp(0.0, 1.0);
        self.current_hsv_rgb()
    }

    fn set_hue(&mut self, hue: f32) -> u32 {
        self.hue = hue.clamp(0.0, 360.0);
        self.current_hsv_rgb()
    }
}

impl DesktopView {
    pub(super) fn set_accent_color(
        &mut self,
        accent: AccentColor,
        save: bool,
        sync_picker: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.accent_color = accent;
        app_theme::set_accent(accent);
        if sync_picker {
            self.accent_picker.sync_from_accent(accent, cx);
        }
        if save {
            self.save_preferences();
        }
        window.refresh();
        cx.notify();
    }

    pub(super) fn update_accent_from_sv(
        &mut self,
        sat: f32,
        val: f32,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = self.accent_picker.set_sv(sat, val);
        self.accent_picker.sync_hex_field(picked, cx);
        self.set_accent_color(AccentColor::custom(picked), save, false, window, cx);
    }

    pub(super) fn update_accent_from_hue(
        &mut self,
        hue: f32,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = self.accent_picker.set_hue(hue);
        self.accent_picker.sync_hex_field(picked, cx);
        self.set_accent_color(AccentColor::custom(picked), save, false, window, cx);
    }

    pub(super) fn commit_accent_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_preferences();
        window.refresh();
        cx.notify();
    }

    pub(super) fn open_accent_color_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_section = super::admin::SettingsSection::Appearance;
        self.accent_picker.expanded = true;
        self.accent_picker.sync_from_accent(self.accent_color, cx);
        self.open_settings_dialog(window, cx);
    }

    pub(super) fn settings_accent_section(&self, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let current_mode = app_theme::current_theme();
        let active_rgb = self.accent_color.display_rgb(current_mode);
        let is_custom = self.accent_color != AccentColor::Default;
        let is_non_preset_custom = is_custom
            && !ACCENT_PRESETS
                .iter()
                .any(|preset| preset.color == self.accent_color);
        let expanded = self.accent_picker.expanded;
        let hex_label = format_hex_rgb(active_rgb);
        let toggle_active = expanded || is_non_preset_custom;

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("强调色", "Accent color")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(is_custom, |row| {
                        row.child(
                            command_button(
                                "settings-accent-reset",
                                tr("重置", "Reset"),
                                false,
                                true,
                            )
                            .tooltip(tooltip(
                                tr("恢复默认青绿强调色", "Restore default teal accent").to_owned(),
                            ))
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.set_accent_color(
                                        AccentColor::Default,
                                        true,
                                        true,
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .child(
                        div()
                            .id("settings-accent-palette-toggle")
                            .role(Role::Button)
                            .aria_label(tr("自定义全色调色板", "Customize full-color palette"))
                            .tab_index(0)
                            .h(px(27.))
                            .px(px(9.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(if toggle_active {
                                t.brand_border
                            } else {
                                t.border_strong
                            }))
                            .bg(rgb(if toggle_active { t.brand_bg } else { t.card }))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(rgb(if toggle_active { t.active } else { t.hover }))
                            })
                            .focus_visible(move |s| s.border_color(rgb(t.brand)))
                            .tooltip(tooltip(
                                if expanded {
                                    tr("收起全色调色板", "Hide full-color palette")
                                } else {
                                    tr("打开全色调色板", "Open full-color palette")
                                }
                                .to_owned(),
                            ))
                            .child(
                                div()
                                    .size(px(12.))
                                    .rounded(px(999.))
                                    .bg(rgb(active_rgb))
                                    .border_1()
                                    .border_color(rgba(if app_theme::is_light() {
                                        0x0f172a38
                                    } else {
                                        0xffffff44
                                    })),
                            )
                            .child(
                                div()
                                    .font_family(mono_font())
                                    .text_size(px(11.5))
                                    .text_color(rgb(if toggle_active {
                                        t.brand_text
                                    } else {
                                        t.text
                                    }))
                                    .child(hex_label),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgb(if toggle_active {
                                        t.brand_text
                                    } else {
                                        t.subtle
                                    }))
                                    .child(if expanded { "▴" } else { "▾" }),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.accent_picker.expanded = !view.accent_picker.expanded;
                                if view.accent_picker.expanded {
                                    view.accent_picker.sync_from_accent(view.accent_color, cx);
                                }
                                window.refresh();
                                cx.notify();
                            })),
                    ),
            );

        let swatches_row = div()
            .pt(px(10.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(7.))
            .children(ACCENT_PRESETS.iter().enumerate().map(|(idx, preset)| {
                let selected = self.accent_color == preset.color;
                let swatch = preset.swatch_rgb;
                let label = if is_zh() {
                    preset.name_zh
                } else {
                    preset.name_en
                };
                let dot_fg = best_contrast_fg(swatch, 0xffffff, 0x0f1316);
                let target_color = preset.color;
                div()
                    .id(("settings-accent-preset", idx))
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(selected)
                    .tab_index(0)
                    .size(px(22.))
                    .rounded(px(999.))
                    .p(px(2.))
                    .border_1()
                    .border_color(rgb(if selected { t.brand } else { t.panel }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| {
                        s.border_color(rgb(if selected { t.brand } else { t.border_strong }))
                    })
                    .focus_visible(move |s| s.border_color(rgb(t.brand)))
                    .tooltip(tooltip(label.to_owned()))
                    .child(
                        div()
                            .size(px(16.))
                            .rounded(px(999.))
                            .bg(rgb(swatch))
                            .border_1()
                            .border_color(rgba(if app_theme::is_light() {
                                0x0f172a28
                            } else {
                                0xffffff30
                            }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(selected, |inner| {
                                inner.child(div().size(px(6.)).rounded(px(999.)).bg(rgb(dot_fg)))
                            }),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.set_accent_color(target_color, true, true, window, cx);
                    }))
            }))
            .child(
                div()
                    .id("settings-accent-custom-wheel")
                    .role(Role::Button)
                    .aria_label(tr("全色调色板", "Full-color palette"))
                    .aria_selected(is_non_preset_custom || expanded)
                    .tab_index(0)
                    .size(px(22.))
                    .rounded(px(999.))
                    .p(px(2.))
                    .border_1()
                    .border_color(rgb(if is_non_preset_custom || expanded {
                        t.brand
                    } else {
                        t.panel
                    }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| {
                        s.border_color(rgb(if is_non_preset_custom || expanded {
                            t.brand
                        } else {
                            t.border_strong
                        }))
                    })
                    .focus_visible(move |s| s.border_color(rgb(t.brand)))
                    .tooltip(tooltip(tr("自定义任意颜色…", "Pick any color…").to_owned()))
                    .child(spectrum_wheel_icon(16.0))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.accent_picker.expanded = !view.accent_picker.expanded;
                        if view.accent_picker.expanded {
                            view.accent_picker.sync_from_accent(view.accent_color, cx);
                        }
                        window.refresh();
                        cx.notify();
                    })),
            );

        div()
            .flex()
            .flex_col()
            .py(px(15.))
            .border_b_1()
            .border_color(rgb(t.border))
            .child(header)
            .child(swatches_row)
            .when(expanded, |section| {
                section.child(self.full_color_palette_panel(cx))
            })
    }

    fn full_color_palette_panel(&self, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let hue = self.accent_picker.hue;
        let sat = self.accent_picker.sat;
        let val = self.accent_picker.val;
        let current_rgb = self.accent_picker.current_hsv_rgb();
        let is_custom = self.accent_color != AccentColor::Default;

        let sv_plane = self.sv_gradient_canvas(hue, sat, val, current_rgb, cx);
        let hue_slider = self.hue_spectrum_slider(hue, cx);

        let h_deg = hue.round().clamp(0.0, 360.0) as u16;
        let s_pct = (sat * 100.0).round().clamp(0.0, 100.0) as u16;
        let b_pct = (val * 100.0).round().clamp(0.0, 100.0) as u16;

        let controls_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(26.))
                            .flex_shrink_0()
                            .rounded(px(6.))
                            .bg(rgb(current_rgb))
                            .border_1()
                            .border_color(rgb(t.border_strong)),
                    )
                    .child(
                        div()
                            .w(px(94.))
                            .flex_shrink_0()
                            .font_family(mono_font())
                            .child(self.accent_picker.hex_input.clone()),
                    )
                    .child(
                        div()
                            .font_family(mono_font())
                            .text_size(px(11.))
                            .text_color(rgb(t.subtle))
                            .whitespace_nowrap()
                            .child(format!("H {h_deg}°  S {s_pct}%  B {b_pct}%")),
                    ),
            )
            .child(
                command_button(
                    "settings-accent-restore-teal",
                    tr("恢复默认青绿", "Default Teal"),
                    false,
                    is_custom,
                )
                .when(is_custom, |btn| {
                    btn.on_click(cx.listener(|view, _, window, cx| {
                        view.set_accent_color(AccentColor::Default, true, true, window, cx);
                    }))
                }),
            );

        div()
            .mt(px(12.))
            .p(px(12.))
            .rounded(px(8.))
            .bg(rgb(t.sidebar_bg))
            .border_1()
            .border_color(rgb(t.border))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(sv_plane)
            .child(hue_slider)
            .child(controls_row)
    }

    fn sv_gradient_canvas(
        &self,
        hue: f32,
        sat: f32,
        val: f32,
        current_rgb: u32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = theme();
        let prepaint_bounds = self.accent_picker.sv_bounds.clone();
        let down_bounds = self.accent_picker.sv_bounds.clone();
        let down_dragging = self.accent_picker.dragging.clone();
        let move_dragging = self.accent_picker.dragging.clone();
        let up_dragging = self.accent_picker.dragging.clone();
        let move_view = cx.weak_entity();
        let up_view = cx.weak_entity();

        div()
            .id("accent-sv-plane")
            .w_full()
            .h(px(148.))
            .rounded(px(6.))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(t.border_strong))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    let bounds = down_bounds.get();
                    if let Some((s, v)) = sv_from_point(bounds, event.position) {
                        down_dragging.set(Some(DragTarget::SvPlane));
                        view.update_accent_from_sv(s, v, false, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        prepaint_bounds.set(bounds);
                    },
                    move |bounds, _, window, _| {
                        const STRIPS: usize = 72;
                        let height = f32::from(bounds.size.height).max(1.0);
                        for i in 0..STRIPS {
                            let y0 = height * (i as f32) / (STRIPS as f32);
                            let y1 = height * ((i + 1) as f32) / (STRIPS as f32);
                            let strip_h = (y1 - y0) + if i + 1 < STRIPS { 0.75 } else { 0.0 };
                            let v = 1.0 - (i as f32 + 0.5) / (STRIPS as f32);
                            let left_c = hsv_to_rgb(hue, 0.0, v);
                            let right_c = hsv_to_rgb(hue, 1.0, v);
                            let strip_bounds = Bounds::new(
                                point(bounds.left(), bounds.top() + px(y0)),
                                size(bounds.size.width, px(strip_h)),
                            );
                            let bg = linear_gradient(
                                90.0,
                                linear_color_stop(rgb(left_c), 0.0),
                                linear_color_stop(rgb(right_c), 1.0),
                            )
                            .color_space(ColorSpace::Srgb);
                            window.paint_quad(fill(strip_bounds, bg));
                        }

                        let cx_pos = bounds.left() + bounds.size.width * sat.clamp(0.0, 1.0);
                        let cy_pos =
                            bounds.top() + bounds.size.height * (1.0 - val.clamp(0.0, 1.0));
                        let center = point(cx_pos, cy_pos);
                        dot(window, center, px(16.), rgba(0x00000099).into());
                        dot(window, center, px(14.), rgb(0xffffff).into());
                        dot(window, center, px(10.), rgb(current_rgb).into());

                        let move_dragging_inner = move_dragging.clone();
                        let move_view_inner = move_view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            if move_dragging_inner.get() != Some(DragTarget::SvPlane) {
                                return;
                            }
                            if event.pressed_button != Some(MouseButton::Left) {
                                move_dragging_inner.set(None);
                                move_view_inner
                                    .update(cx, |view, cx| view.commit_accent_drag(window, cx))
                                    .ok();
                                return;
                            }
                            if let Some((s, v)) = sv_from_point(bounds, event.position) {
                                move_view_inner
                                    .update(cx, |view, cx| {
                                        view.update_accent_from_sv(s, v, false, window, cx)
                                    })
                                    .ok();
                            }
                            cx.stop_propagation();
                        });

                        let up_dragging_inner = up_dragging.clone();
                        let up_view_inner = up_view.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && up_dragging_inner.get() == Some(DragTarget::SvPlane)
                            {
                                up_dragging_inner.set(None);
                                up_view_inner
                                    .update(cx, |view, cx| view.commit_accent_drag(window, cx))
                                    .ok();
                            }
                        });
                    },
                )
                .size_full(),
            )
    }

    fn hue_spectrum_slider(&self, hue: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let prepaint_bounds = self.accent_picker.hue_bounds.clone();
        let down_bounds = self.accent_picker.hue_bounds.clone();
        let down_dragging = self.accent_picker.dragging.clone();
        let move_dragging = self.accent_picker.dragging.clone();
        let up_dragging = self.accent_picker.dragging.clone();
        let move_view = cx.weak_entity();
        let up_view = cx.weak_entity();

        div()
            .id("accent-hue-slider")
            .w_full()
            .h(px(20.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    let bounds = down_bounds.get();
                    if let Some(new_hue) = hue_from_point(bounds, event.position) {
                        down_dragging.set(Some(DragTarget::HueBar));
                        view.update_accent_from_hue(new_hue, false, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        prepaint_bounds.set(bounds);
                    },
                    move |bounds, _, window, _| {
                        const STOPS: [u32; 7] = [
                            0xff0000, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0xff0000,
                        ];
                        let total_w = f32::from(bounds.size.width).max(16.0);
                        let inset = 8.0f32.min(total_w * 0.25);
                        let usable_w = (total_w - 2.0 * inset).max(1.0);
                        let track_h = 12.0f32;
                        let track_top =
                            bounds.top() + px((f32::from(bounds.size.height) - track_h) * 0.5);
                        let radius = px(track_h * 0.5);

                        let left_cap = Bounds::new(
                            point(bounds.left(), track_top),
                            size(px(inset + 0.75), px(track_h)),
                        );
                        window.paint_quad(fill(left_cap, rgb(STOPS[0])).corner_radii(Corners {
                            top_left: radius,
                            bottom_left: radius,
                            top_right: px(0.),
                            bottom_right: px(0.),
                        }));

                        for i in 0..6 {
                            let x0 = inset + usable_w * (i as f32) / 6.0;
                            let x1 = inset + usable_w * ((i + 1) as f32) / 6.0;
                            let seg_w = (x1 - x0) + 0.75;
                            let seg_bounds = Bounds::new(
                                point(bounds.left() + px(x0), track_top),
                                size(px(seg_w), px(track_h)),
                            );
                            let bg = linear_gradient(
                                90.0,
                                linear_color_stop(rgb(STOPS[i]), 0.0),
                                linear_color_stop(rgb(STOPS[i + 1]), 1.0),
                            )
                            .color_space(ColorSpace::Srgb);
                            window.paint_quad(fill(seg_bounds, bg));
                        }

                        let right_cap = Bounds::new(
                            point(bounds.left() + px(total_w - inset), track_top),
                            size(px(inset), px(track_h)),
                        );
                        window.paint_quad(fill(right_cap, rgb(STOPS[6])).corner_radii(Corners {
                            top_left: px(0.),
                            bottom_left: px(0.),
                            top_right: radius,
                            bottom_right: radius,
                        }));

                        let track_outline = Bounds::new(
                            point(bounds.left(), track_top),
                            size(bounds.size.width, px(track_h)),
                        );
                        let border_col: Hsla = rgba(if app_theme::is_light() {
                            0x0f172a28
                        } else {
                            0xffffff24
                        })
                        .into();
                        window.paint_quad(quad(
                            track_outline,
                            Corners::all(radius),
                            rgba(0x00000000),
                            Edges::all(px(1.)),
                            border_col,
                            Default::default(),
                        ));

                        let t_hue = (hue / 360.0).clamp(0.0, 1.0);
                        let knob_x = bounds.left() + px(inset + t_hue * usable_w);
                        let knob_y = bounds.top() + bounds.size.height * 0.5;
                        let pure_hue_rgb = hsv_to_rgb(hue, 1.0, 1.0);
                        dot(
                            window,
                            point(knob_x, knob_y),
                            px(17.),
                            rgba(0x00000088).into(),
                        );
                        dot(window, point(knob_x, knob_y), px(15.), rgb(0xffffff).into());
                        dot(
                            window,
                            point(knob_x, knob_y),
                            px(10.),
                            rgb(pure_hue_rgb).into(),
                        );

                        let move_dragging_inner = move_dragging.clone();
                        let move_view_inner = move_view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            if move_dragging_inner.get() != Some(DragTarget::HueBar) {
                                return;
                            }
                            if event.pressed_button != Some(MouseButton::Left) {
                                move_dragging_inner.set(None);
                                move_view_inner
                                    .update(cx, |view, cx| view.commit_accent_drag(window, cx))
                                    .ok();
                                return;
                            }
                            if let Some(new_hue) = hue_from_point(bounds, event.position) {
                                move_view_inner
                                    .update(cx, |view, cx| {
                                        view.update_accent_from_hue(new_hue, false, window, cx)
                                    })
                                    .ok();
                            }
                            cx.stop_propagation();
                        });

                        let up_dragging_inner = up_dragging.clone();
                        let up_view_inner = up_view.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && up_dragging_inner.get() == Some(DragTarget::HueBar)
                            {
                                up_dragging_inner.set(None);
                                up_view_inner
                                    .update(cx, |view, cx| view.commit_accent_drag(window, cx))
                                    .ok();
                            }
                        });
                    },
                )
                .size_full(),
            )
    }
}

fn sv_from_point(bounds: Bounds<Pixels>, pos: gpui::Point<Pixels>) -> Option<(f32, f32)> {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.5 || h <= 0.5 {
        return None;
    }
    let s = ((f32::from(pos.x) - f32::from(bounds.left())) / w).clamp(0.0, 1.0);
    let v = (1.0 - (f32::from(pos.y) - f32::from(bounds.top())) / h).clamp(0.0, 1.0);
    Some((s, v))
}

fn hue_from_point(bounds: Bounds<Pixels>, pos: gpui::Point<Pixels>) -> Option<f32> {
    let w = f32::from(bounds.size.width);
    if w <= 1.0 {
        return None;
    }
    let inset = 8.0f32.min(w * 0.25);
    let usable = (w - 2.0 * inset).max(1.0);
    let t = ((f32::from(pos.x) - (f32::from(bounds.left()) + inset)) / usable).clamp(0.0, 1.0);
    Some(t * 360.0)
}

fn spectrum_wheel_icon(size_px: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let cx = f32::from(bounds.left()) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.top()) + f32::from(bounds.size.height) * 0.5;
            let r = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5;
            const SEGMENTS: usize = 12;
            let step = std::f32::consts::TAU / SEGMENTS as f32;
            for i in 0..SEGMENTS {
                let a0 = (i as f32) * step - std::f32::consts::FRAC_PI_2;
                let a1 = ((i + 1) as f32) * step - std::f32::consts::FRAC_PI_2 + 0.04;
                let hue = (i as f32) * (360.0 / SEGMENTS as f32);
                let color: Hsla = rgb(hsv_to_rgb(hue, 0.85, 0.96)).into();
                let mut builder = PathBuilder::fill();
                builder.move_to(point(px(cx), px(cy)));
                builder.line_to(point(px(cx + r * a0.cos()), px(cy + r * a0.sin())));
                let mid = 0.5 * (a0 + a1);
                builder.line_to(point(px(cx + r * mid.cos()), px(cy + r * mid.sin())));
                builder.line_to(point(px(cx + r * a1.cos()), px(cy + r * a1.sin())));
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            }
            dot(
                window,
                point(px(cx), px(cy)),
                px(r * 0.72),
                rgb(theme().panel).into(),
            );
        },
    )
    .size(px(size_px))
}
