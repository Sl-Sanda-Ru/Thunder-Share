//! Visual design system: palette, global style, and reusable widgets
//! (cards, buttons, stepper, progress ring, toggles, modals).

use std::collections::VecDeque;

use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, Pos2, Rect, Response, RichText, Sense, Shadow, Stroke, StrokeKind, Ui, Vec2,
};
use tshare_core::util::fmt_rate;

/// Primary blue (light theme). Dark theme uses a lighter tonal variant, see [`accent`].
pub const ACCENT_LIGHT: Color32 = Color32::from_rgb(0x25, 0x63, 0xeb);
pub const ACCENT_DARKMODE: Color32 = Color32::from_rgb(0x5b, 0x8c, 0xff);

static ACCENT_NOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x5b8cff);

/// Accent colour for the current theme (updated by [`Pal::of`] every frame).
pub fn accent() -> Color32 {
    let v = ACCENT_NOW.load(std::sync::atomic::Ordering::Relaxed);
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Inter SemiBold, used for headings and emphasis.
pub fn semibold() -> egui::FontFamily {
    egui::FontFamily::Name("semibold".into())
}
pub const OK: Color32 = Color32::from_rgb(0x22, 0xc5, 0x5e);
pub const WARN: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
pub const BAD: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);

/// Colours that depend on light/dark mode.
#[derive(Clone, Copy)]
pub struct Pal {
    pub accent: Color32,
    pub bg: Color32,
    pub bar: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub track: Color32,
    pub shadow: Shadow,
}

impl Pal {
    pub fn of(ctx: &egui::Context) -> Pal {
        let p = Pal::for_mode(ctx.style().visuals.dark_mode);
        let a = p.accent;
        ACCENT_NOW.store(((a.r() as u32) << 16) | ((a.g() as u32) << 8) | a.b() as u32, std::sync::atomic::Ordering::Relaxed);
        p
    }

    pub fn for_mode(dark: bool) -> Pal {
        if dark {
            Pal {
                accent: ACCENT_DARKMODE,
                bg: Color32::from_rgb(0x0e, 0x10, 0x15),
                bar: Color32::from_rgb(0x13, 0x16, 0x1d),
                card: Color32::from_rgb(0x18, 0x1b, 0x23),
                card_hover: Color32::from_rgb(0x1e, 0x22, 0x2c),
                border: Color32::from_rgb(0x2a, 0x2f, 0x3b),
                text: Color32::from_rgb(0xe8, 0xea, 0xf0),
                muted: Color32::from_rgb(0x8b, 0x93, 0xa7),
                track: Color32::from_rgb(0x26, 0x2b, 0x36),
                shadow: Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(90) },
            }
        } else {
            Pal {
                accent: ACCENT_LIGHT,
                bg: Color32::from_rgb(0xf8, 0xfa, 0xfc),
                bar: Color32::from_rgb(0xff, 0xff, 0xff),
                card: Color32::from_rgb(0xff, 0xff, 0xff),
                card_hover: Color32::from_rgb(0xf1, 0xf5, 0xfd),
                border: Color32::from_rgb(0xe4, 0xec, 0xfc),
                text: Color32::from_rgb(0x0f, 0x17, 0x2a),
                muted: Color32::from_rgb(0x47, 0x55, 0x69),
                track: Color32::from_rgb(0xe8, 0xee, 0xf8),
                shadow: Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(22) },
            }
        }
    }
}

/// Install fonts sizes, spacing and widget styling for both themes.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("inter".into(), std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf"))));
    fonts.font_data.insert(
        "inter-semibold".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf"))),
    );
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "inter".into());
    let mut sb = vec!["inter-semibold".to_string()];
    sb.extend(fallback);
    fonts.families.insert(semibold(), sb);
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| {
        use egui::TextStyle::*;
        style.text_styles = [
            (Heading, FontId::new(24.0, semibold())),
            (Body, FontId::proportional(15.0)),
            (Monospace, FontId::monospace(14.0)),
            (Button, FontId::proportional(15.0)),
            (Small, FontId::proportional(12.5)),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 8.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.slider_width = 200.0;
        style.spacing.window_margin = Margin::same(20);
        let v = &mut style.visuals;
        v.window_corner_radius = CornerRadius::same(16);
        v.menu_corner_radius = CornerRadius::same(10);
        v.selection.bg_fill = ACCENT_DARKMODE;
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        v.hyperlink_color = ACCENT_DARKMODE;
        for w in
            [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open]
        {
            w.corner_radius = CornerRadius::same(10);
        }
        v.widgets.hovered.expansion = 0.0;
        v.widgets.active.expansion = 0.0;
    });
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        let p = Pal::for_mode(true);
        s.visuals.panel_fill = p.bg;
        s.visuals.window_fill = p.card;
        s.visuals.extreme_bg_color = Color32::from_rgb(0x11, 0x13, 0x19);
        s.visuals.faint_bg_color = p.card_hover;
        s.visuals.window_stroke = Stroke::new(1.0_f32, p.border);
        s.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x23, 0x27, 0x32);
        s.visuals.widgets.inactive.bg_fill = Color32::from_rgb(0x23, 0x27, 0x32);
        s.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2c, 0x31, 0x3e);
        s.visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x2c, 0x31, 0x3e);
    });
    ctx.style_mut_of(egui::Theme::Light, |s| {
        let p = Pal::for_mode(false);
        s.visuals.selection.bg_fill = ACCENT_LIGHT;
        s.visuals.hyperlink_color = ACCENT_LIGHT;
        s.visuals.panel_fill = p.bg;
        s.visuals.window_fill = p.card;
        s.visuals.extreme_bg_color = Color32::from_rgb(0xf0, 0xf3, 0xf9);
        s.visuals.faint_bg_color = p.card_hover;
        s.visuals.window_stroke = Stroke::new(1.0_f32, p.border);
        s.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(0xec, 0xef, 0xf6);
        s.visuals.widgets.inactive.bg_fill = Color32::from_rgb(0xec, 0xef, 0xf6);
        s.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xe2, 0xe7, 0xf2);
        s.visuals.widgets.hovered.bg_fill = Color32::from_rgb(0xe2, 0xe7, 0xf2);
    });
}

/// Lay out `add` in a horizontally centred column of at most `max_w` pixels.
pub fn centered_column(ui: &mut Ui, max_w: f32, add: impl FnOnce(&mut Ui)) {
    let w = ui.available_width().min(max_w);
    let pad = ((ui.available_width() - w) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width(w);
            add(ui);
        });
    });
}

pub fn logo(ui: &mut Ui, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same((size * 0.28) as u8), accent());
    let c = r.center();
    let s = size / 26.0;
    let bolt = [
        Pos2::new(c.x + 2.0 * s, c.y - 9.0 * s),
        Pos2::new(c.x - 5.0 * s, c.y + 1.5 * s),
        Pos2::new(c.x - 0.5 * s, c.y + 1.5 * s),
        Pos2::new(c.x - 2.0 * s, c.y + 9.0 * s),
        Pos2::new(c.x + 5.0 * s, c.y - 1.5 * s),
        Pos2::new(c.x + 0.5 * s, c.y - 1.5 * s),
    ];
    p.add(egui::Shape::convex_polygon(bolt[..3].to_vec(), Color32::WHITE, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(vec![bolt[2], bolt[3], bolt[4], bolt[5]], Color32::WHITE, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(vec![bolt[0], bolt[2], bolt[5]], Color32::WHITE, Stroke::NONE));
}

/// How much of the stepper fits in a given width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepperFit {
    /// Every step's label, long connectors.
    AllLabels,
    /// Every step's label, short connectors.
    AllLabelsTight,
    /// Only the current step's label, short connectors.
    CurrentLabel,
    /// Numbered circles only; labels become hover tooltips.
    CirclesOnly,
    /// Nothing fits.
    Hidden,
}

/// Pick the richest stepper layout that fits in `max_width`.
/// `label_widths` are the measured label widths, `sp` the horizontal item spacing.
pub fn stepper_fit(label_widths: &[f32], current: usize, sp: f32, max_width: f32) -> StepperFit {
    let n = label_widths.len();
    if n == 0 {
        return StepperFit::Hidden;
    }
    let nf = n as f32;
    let cur = label_widths[current.min(n - 1)];
    // circles + labels + connectors, plus one spacing between each item.
    let all = |line: f32| 24.0 * nf + label_widths.iter().sum::<f32>() + line * (nf - 1.0) + (3.0 * nf - 1.0) * sp;
    let current_only = 24.0 * nf + cur + 12.0 * (nf - 1.0) + (2.0 * nf) * sp;
    let circles = 24.0 * nf + 10.0 * (nf - 1.0) + (2.0 * nf - 1.0) * sp;
    if all(26.0) <= max_width {
        StepperFit::AllLabels
    } else if all(12.0) <= max_width {
        StepperFit::AllLabelsTight
    } else if current_only <= max_width {
        StepperFit::CurrentLabel
    } else if circles <= max_width {
        StepperFit::CirclesOnly
    } else {
        StepperFit::Hidden
    }
}

/// Horizontal step indicator: ① Connect ── ② Choose ── …
/// It shrinks to fit `max_width`: all labels, then only the current one, then circles only.
pub fn stepper(ui: &mut Ui, pal: &Pal, labels: &[&str], current: usize, max_width: f32) {
    let size = ui.style().text_styles.get(&egui::TextStyle::Body).map_or(14.0, |f| f.size);
    let font = FontId::new(size, semibold());
    let widths: Vec<f32> =
        labels.iter().map(|l| ui.fonts(|f| f.layout_no_wrap(l.to_string(), font.clone(), Color32::WHITE).size().x)).collect();
    let fit = stepper_fit(&widths, current, ui.spacing().item_spacing.x, max_width);
    let line = match fit {
        StepperFit::AllLabels => 26.0,
        StepperFit::AllLabelsTight | StepperFit::CurrentLabel => 12.0,
        StepperFit::CirclesOnly => 10.0,
        StepperFit::Hidden => return,
    };
    for (i, l) in labels.iter().enumerate() {
        let done = i < current;
        let now = i == current;
        let (r, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
        let fill = if done || now { accent() } else { pal.track };
        ui.painter().circle_filled(r.center(), 12.0, fill);
        let glyph = if done { "✔".to_string() } else { (i + 1).to_string() };
        let tc = if done || now { Color32::WHITE } else { pal.muted };
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(12.5), tc);
        let show_label = matches!(fit, StepperFit::AllLabels | StepperFit::AllLabelsTight) || (fit == StepperFit::CurrentLabel && now);
        if show_label {
            ui.label(RichText::new(*l).color(if now { pal.text } else { pal.muted }).family(semibold()));
        } else {
            resp.on_hover_text(*l);
        }
        if i + 1 < labels.len() {
            let (lr, _) = ui.allocate_exact_size(Vec2::new(line, 24.0), Sense::hover());
            ui.painter().line_segment(
                [Pos2::new(lr.left(), lr.center().y), Pos2::new(lr.right(), lr.center().y)],
                Stroke::new(2.0_f32, if done { accent() } else { pal.track }),
            );
        }
    }
}

pub fn icon_button(ui: &mut Ui, pal: &Pal, glyph: &str, tip: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(glyph).size(16.0).color(pal.text))
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(10)
            .min_size(Vec2::new(44.0, 40.0)),
    )
    .on_hover_text(tip)
}

fn card_frame(pal: &Pal, fill: Color32, stroke: Color32) -> egui::Frame {
    let _ = pal;
    egui::Frame::new().fill(fill).stroke(Stroke::new(1.0_f32, stroke)).corner_radius(16).inner_margin(Margin::same(20))
}

pub fn card(ui: &mut Ui, pal: &Pal, add: impl FnOnce(&mut Ui)) {
    card_frame(pal, pal.card, pal.border).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// Card that highlights on hover/selection and reports clicks on its background.
pub fn card_selectable(ui: &mut Ui, pal: &Pal, selected: bool, id_salt: impl std::hash::Hash, add: impl FnOnce(&mut Ui)) -> Response {
    let id = ui.id().with(("card_sel", id_salt));
    // Register the card-wide click area *before* the contents (using last frame's rect),
    // so buttons inside the card are on top and receive their own clicks.
    let prev = ui.ctx().read_response(id);
    let bg = prev.as_ref().map(|r| ui.interact(r.rect, id, Sense::click()));
    let hovered = bg.as_ref().is_some_and(|r| r.hovered());
    let fill = if hovered { pal.card_hover } else { pal.card };
    let stroke = if selected { accent() } else { pal.border };
    let inner = card_frame(pal, fill, stroke).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    match bg {
        Some(r) => r,
        // First frame: register the rect so next frame can put it underneath the contents.
        None => ui.interact(inner.response.rect, id, Sense::hover()),
    }
}

pub fn hero(ui: &mut Ui, pal: &Pal, title: &str, sub: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).size(30.0).family(semibold()).color(pal.text));
    ui.add_space(2.0);
    ui.label(RichText::new(sub).size(15.5).color(pal.muted));
    ui.add_space(18.0);
}

/// Status dot with a soft pulse. It animates at about 30 fps only while the window is
/// focused and visible; otherwise it is drawn still and requests no repaints.
pub fn pulse_dot(ui: &mut Ui, color: Color32) {
    let (t, animate) = ui.input(|i| {
        let vp = i.viewport();
        (i.time as f32, vp.focused.unwrap_or(true) && !vp.minimized.unwrap_or(false))
    });
    let (r, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
    let phase = if animate { (t * 1.4).fract() } else { 0.4 };
    ui.painter().circle_filled(r.center(), 8.0 + 9.0 * phase, color.gamma_multiply(0.35 * (1.0 - phase)));
    ui.painter().circle_filled(r.center(), 7.0, color);
    if animate {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
}

pub fn avatar(ui: &mut Ui, name: &str, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 22.0, color.gamma_multiply(0.18));
    ui.painter().circle_stroke(r.center(), 21.0, Stroke::new(1.5_f32, color.gamma_multiply(0.6)));
    let initial = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, initial, FontId::proportional(19.0), color);
}

pub fn chip(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::new().fill(color.gamma_multiply(0.15)).corner_radius(20).inner_margin(Margin::symmetric(9, 2)).show(ui, |ui| {
        ui.label(RichText::new(text).size(12.0).family(semibold()).color(color));
    });
}

pub fn primary_button(text: &str) -> egui::Button<'static> {
    let a = accent();
    egui::Button::new(RichText::new(text.to_string()).size(15.5).family(semibold()).color(Color32::WHITE))
        .fill(a)
        .stroke(Stroke::new(1.0_f32, a.gamma_multiply(0.85)))
        .corner_radius(12)
        .min_size(Vec2::new(160.0, 44.0))
}

pub fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.add(primary_button(text))
}

pub fn secondary(ui: &mut Ui, pal: &Pal, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(15.0).color(pal.text))
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12)
            .min_size(Vec2::new(110.0, 44.0)),
    )
}

pub fn danger(ui: &mut Ui, pal: &Pal, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(15.0).color(BAD))
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, BAD.gamma_multiply(0.5)))
            .corner_radius(12)
            .min_size(Vec2::new(110.0, 44.0)),
    )
}

/// Dashed drop target.
pub fn drop_zone(ui: &mut Ui, pal: &Pal, hovering: bool, height: f32, add: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 18.0, if hovering { accent().gamma_multiply(0.10) } else { pal.card });
    let col = if hovering { accent() } else { pal.border };
    let r = rect.shrink(1.0);
    let dash = |a: Pos2, b: Pos2| {
        let len = a.distance(b);
        let dir = (b - a) / len;
        let mut t = 14.0;
        while t < len - 14.0 {
            let e = (t + 9.0).min(len - 14.0);
            p.line_segment([a + dir * t, a + dir * e], Stroke::new(2.0_f32, col));
            t += 16.0;
        }
    };
    dash(r.left_top(), r.right_top());
    dash(r.left_bottom(), r.right_bottom());
    dash(r.left_top(), r.left_bottom());
    dash(r.right_top(), r.right_bottom());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(12.0)).layout(egui::Layout::top_down(egui::Align::Center)));
    add(&mut child);
}

/// Filled circle with a glyph.
pub fn badge(ui: &mut Ui, color: Color32, glyph: &str, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().circle_filled(r.center(), size / 2.0, color.gamma_multiply(0.16));
    ui.painter().circle_filled(r.center(), size * 0.36, color);
    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(size * 0.36), Color32::WHITE);
}

/// Circular progress ring with centred label.
pub fn ring(ui: &mut Ui, pal: &Pal, frac: f32, size: f32, color: Color32, label: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let c = r.center();
    let rad = size / 2.0 - 10.0;
    let p = ui.painter();
    p.circle_stroke(c, rad, Stroke::new(12.0_f32, pal.track));
    let frac = frac.clamp(0.0, 1.0);
    if frac > 0.0 {
        let n = (120.0 * frac).max(2.0) as usize;
        let start = -std::f32::consts::FRAC_PI_2;
        let pts: Vec<Pos2> = (0..=n)
            .map(|i| {
                let a = start + std::f32::consts::TAU * frac * i as f32 / n as f32;
                Pos2::new(c.x + rad * a.cos(), c.y + rad * a.sin())
            })
            .collect();
        p.add(egui::Shape::line(pts.clone(), Stroke::new(12.0_f32, color)));
        p.circle_filled(pts[0], 6.0, color);
        p.circle_filled(*pts.last().unwrap(), 6.0, color);
    }
    p.text(c, egui::Align2::CENTER_CENTER, label, FontId::proportional(size * 0.2), pal.text);
}

pub fn bar(ui: &mut Ui, pal: &Pal, frac: f32, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 8.0), Sense::hover());
    ui.painter().rect_filled(r, 4.0, pal.track);
    let mut f = r;
    f.set_width(r.width() * frac.clamp(0.0, 1.0));
    ui.painter().rect_filled(f, 4.0, color);
}

pub fn sparkline(ui: &mut Ui, pal: &Pal, data: &VecDeque<f32>, height: f32) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let max = data.iter().copied().fold(1.0f32, f32::max);
    let n = data.len().max(2);
    let pts: Vec<Pos2> = data
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Pos2::new(rect.left() + rect.width() * i as f32 / (n - 1) as f32, rect.bottom() - 4.0 - (rect.height() - 18.0) * (v / max))
        })
        .collect();
    let p = ui.painter();
    p.rect_filled(rect, 10.0, pal.track.gamma_multiply(0.5));
    if pts.len() >= 2 {
        // Soft area fill under the line.
        for w in pts.windows(2) {
            let quad = vec![w[0], w[1], Pos2::new(w[1].x, rect.bottom()), Pos2::new(w[0].x, rect.bottom())];
            p.add(egui::Shape::convex_polygon(quad, accent().gamma_multiply(0.12), Stroke::NONE));
        }
        p.add(egui::Shape::line(pts, Stroke::new(2.0_f32, accent())));
    }
    p.text(
        rect.left_top() + Vec2::new(10.0, 4.0),
        egui::Align2::LEFT_TOP,
        format!("peak {}", fmt_rate(max as f64)),
        FontId::proportional(11.5),
        pal.muted,
    );
    resp.on_hover_text("Throughput over the last minute");
}

pub fn note(ui: &mut Ui, pal: &Pal, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.4)))
        .corner_radius(12)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(pal.text));
        });
}

pub fn section(ui: &mut Ui, pal: &Pal, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.label(RichText::new(title.to_uppercase()).size(12.0).family(semibold()).color(pal.muted));
    ui.add_space(4.0);
    card(ui, pal, add);
    ui.add_space(16.0);
}

/// Settings row: label + description on the left, control on the right.
pub fn row(ui: &mut Ui, pal: &Pal, label: &str, desc: &str, control: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(label).color(pal.text));
            if !desc.is_empty() {
                ui.label(RichText::new(desc).small().color(pal.muted));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
    ui.add_space(6.0);
}

/// iOS-style switch. Keyboard: Tab focuses it (focus ring), Space or Enter toggles.
/// `label` names it for screen readers.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let size = Vec2::new(44.0, 24.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    // egui turns Space/Enter on a focused click-sensing widget into a click.
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (enabled, value) = (ui.is_enabled(), *on);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, value, label));
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let off_col = if ui.visuals().dark_mode { Color32::from_rgb(0x3a, 0x40, 0x4d) } else { Color32::from_rgb(0xcb, 0xd2, 0xdf) };
    let bg = lerp(off_col, accent(), t);
    let bg = if enabled { bg } else { bg.gamma_multiply(0.5) };
    ui.painter().rect_filled(rect, 12.0, bg);
    let x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
    ui.painter().circle_filled(Pos2::new(x, rect.center().y), 9.0, Color32::WHITE);
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(3.0), 15.0, Stroke::new(2.0_f32, accent()), StrokeKind::Outside);
    }
    resp
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// Centred modal card over a dimmed backdrop.
pub fn modal(ctx: &egui::Context, pal: &Pal, id: egui::Id, add: impl FnOnce(&mut Ui)) {
    let screen = ctx.screen_rect();
    egui::Area::new(id.with("backdrop")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (r, _) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(Rect::from_min_size(screen.min, r.size()), 0.0, Color32::from_black_alpha(120));
    });
    egui::Area::new(id).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(20)
            .inner_margin(Margin::same(26))
            .shadow(pal.shadow)
            .show(ui, |ui| {
                ui.set_width(440.0);
                add(ui);
            });
    });
}

/// Application icon (blue rounded square with a white bolt), rendered in code so no
/// image decoder or asset file is needed. Used as the window / taskbar icon.
pub fn app_icon(size: u32) -> egui::IconData {
    let n = size as f32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    // Bolt polygon in a 26-unit box (same shape as `logo`), scaled to the icon.
    let s = n / 26.0;
    let c = (n / 2.0, n / 2.0);
    let bolt = [(2.0, -9.0), (-5.0, 1.5), (-0.5, 1.5), (-2.0, 9.0), (5.0, -1.5), (0.5, -1.5)].map(|(x, y)| (c.0 + x * s, c.1 + y * s));
    let inside_poly = |px: f32, py: f32| {
        let mut inside = false;
        let mut j = bolt.len() - 1;
        for i in 0..bolt.len() {
            let (xi, yi) = bolt[i];
            let (xj, yj) = bolt[j];
            if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    };
    let r = n * 0.22; // corner radius
    let inside_rect = |px: f32, py: f32| {
        let cx = px.clamp(r, n - r);
        let cy = py.clamp(r, n - r);
        (px - cx).powi(2) + (py - cy).powi(2) <= r * r
    };
    let blue = [0x25u8, 0x63, 0xeb];
    for y in 0..size {
        for x in 0..size {
            // 4x supersampling for smooth edges.
            let (mut cover, mut bolt_cover) = (0u32, 0u32);
            for sy in 0..2 {
                for sx in 0..2 {
                    let (px, py) = (x as f32 + 0.25 + sx as f32 * 0.5, y as f32 + 0.25 + sy as f32 * 0.5);
                    if inside_rect(px, py) {
                        cover += 1;
                        if inside_poly(px, py) {
                            bolt_cover += 1;
                        }
                    }
                }
            }
            let i = ((y * size + x) * 4) as usize;
            let t = bolt_cover as f32 / 4.0;
            for k in 0..3 {
                rgba[i + k] = (blue[k] as f32 * (1.0 - t) + 255.0 * t) as u8;
            }
            rgba[i + 3] = (cover * 255 / 4) as u8;
        }
    }
    egui::IconData { rgba, width: size, height: size }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stepper degrades step by step as the room shrinks, and never claims more than it gets.
    #[test]
    fn stepper_shrinks_to_fit() {
        let w = [60.0, 52.0, 55.0, 64.0]; // Connect, Choose, Review, Transfer
        let fit = |max| stepper_fit(&w, 3, 10.0, max);
        assert_eq!(fit(10_000.0), StepperFit::AllLabels);
        // 4 circles + labels + 3 connectors + 11 gaps = 96 + 231 + 78 + 110 = 515.
        assert_eq!(fit(515.0), StepperFit::AllLabels);
        assert_eq!(fit(514.0), StepperFit::AllLabelsTight);
        // Same with 12-point connectors: 96 + 231 + 36 + 110 = 473.
        assert_eq!(fit(473.0), StepperFit::AllLabelsTight);
        assert_eq!(fit(472.0), StepperFit::CurrentLabel);
        // 96 + 64 + 36 + 80 = 276.
        assert_eq!(fit(276.0), StepperFit::CurrentLabel);
        assert_eq!(fit(275.0), StepperFit::CirclesOnly);
        // 96 + 30 + 70 = 196.
        assert_eq!(fit(196.0), StepperFit::CirclesOnly);
        assert_eq!(fit(195.0), StepperFit::Hidden);
        assert_eq!(fit(-50.0), StepperFit::Hidden);
        assert_eq!(stepper_fit(&[], 0, 10.0, 1000.0), StepperFit::Hidden);
    }

    /// The switch is focusable and Space toggles it, like a checkbox.
    #[test]
    fn toggle_works_from_the_keyboard() {
        let ctx = egui::Context::default();
        let on = std::cell::Cell::new(false);
        let id = std::cell::Cell::new(None);
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut v = on.get();
                    let r = toggle(ui, &mut v, "Notifications");
                    on.set(v);
                    id.set(Some(r.id));
                });
            });
        };
        frame(vec![]);
        ctx.memory_mut(|m| m.request_focus(id.get().unwrap()));
        frame(vec![]);
        let space =
            |pressed| egui::Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        frame(vec![space(true)]);
        frame(vec![space(false)]);
        assert!(on.get(), "Space toggles the focused switch");
    }

    /// A button inside a selectable card must receive its own click (the card must not steal it).
    #[test]
    fn button_inside_selectable_card_gets_click() {
        let ctx = egui::Context::default();
        let pal = Pal::for_mode(true);
        let btn_rect = std::cell::Cell::new(Rect::NOTHING);
        let btn_clicks = std::cell::Cell::new(0);
        let card_clicks = std::cell::Cell::new(0);
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let r = card_selectable(ui, &pal, false, 7u32, |ui| {
                        let b = ui.button("Continue");
                        btn_rect.set(b.rect);
                        if b.clicked() {
                            btn_clicks.set(btn_clicks.get() + 1);
                        }
                    });
                    if r.clicked() {
                        card_clicks.set(card_clicks.get() + 1);
                    }
                });
            });
        };
        frame(vec![]);
        frame(vec![]);
        let at = btn_rect.get().center();
        let click =
            |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![click(true)]);
        frame(vec![click(false)]);
        frame(vec![]);
        assert_eq!(btn_clicks.get(), 1, "button should get the click");
        assert_eq!(card_clicks.get(), 0, "card background must not steal the button click");
    }
}
