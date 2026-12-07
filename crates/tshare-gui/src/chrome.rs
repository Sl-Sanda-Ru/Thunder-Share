//! Window chrome shared by every page: top bar, toasts, back links, and small helpers.

use std::time::Duration;

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::config::Theme;

use crate::theme::{self, semibold, Pal};
use crate::{App, Overlay, SaveKind, Step, UiMsg};

impl App {
    pub(crate) fn top_bar(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        ui.horizontal(|ui| {
            theme::logo(ui, 26.0);
            ui.label(RichText::new("Thunder Share").size(18.0).family(semibold()).color(pal.text));
            ui.add_space(24.0);
            if self.overlay == Overlay::None {
                let idx = match self.step {
                    Step::Connect => 0,
                    Step::Select => 1,
                    Step::Review => 2,
                    Step::Transfer | Step::Done => 3,
                };
                // Leave room for the buttons on the right (measured last frame) so the two never
                // overlap on narrow windows or at high display scaling.
                let room = ui.available_width() - self.top_right_w - 16.0;
                theme::stepper(ui, pal, &["Connect", "Choose", "Review", "Transfer"], idx, room);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dark = ui.visuals().dark_mode;
                if theme::icon_button(ui, pal, if dark { "☀" } else { "🌙" }, "Toggle light / dark").clicked() {
                    // A quick action: saved at once (in the background), unlike Settings page edits.
                    let t = if dark { Theme::Light } else { Theme::Dark };
                    self.saved.theme = t;
                    self.settings_edit.theme = t;
                    let s = self.saved.clone();
                    self.save_settings(s, SaveKind::Theme);
                }
                if theme::icon_button(ui, pal, "⚙", "Settings").clicked() {
                    self.toggle_overlay(Overlay::Settings);
                }
                if theme::icon_button(ui, pal, "🕘", "History").clicked() {
                    self.toggle_overlay(Overlay::History);
                }
                let running = self.transfers.iter().filter(|t| !t.state.is_finished()).count();
                let label = if running > 0 { format!("⬆⬇ {running}") } else { "⬆⬇".into() };
                let tip = if self.offers.is_empty() {
                    "Activity".to_string()
                } else {
                    format!("Activity: {} waiting for approval", self.offers.len())
                };
                if theme::icon_button(ui, pal, &label, &tip).clicked() {
                    self.toggle_overlay(Overlay::Activity);
                }
                let w = ui.min_rect().width();
                if (w - self.top_right_w).abs() > 0.5 {
                    self.top_right_w = w;
                    ui.ctx().request_repaint(); // re-fit the stepper with the real width
                }
            });
        });
    }

    pub(crate) fn toasts_area(&mut self, ctx: &egui::Context, pal: &Pal) {
        self.toasts.retain(|t| t.sticky() || t.at.elapsed() < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        egui::Area::new(egui::Id::new("toasts")).order(egui::Order::Tooltip).anchor(egui::Align2::RIGHT_BOTTOM, [-20.0, -20.0]).show(
            ctx,
            |ui| {
                ui.set_max_width(380.0);
                for t in &self.toasts {
                    egui::Frame::new()
                        .fill(pal.card)
                        .stroke(egui::Stroke::new(1.0_f32, pal.border))
                        .corner_radius(12)
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .shadow(pal.shadow)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(egui::vec2(4.0, 18.0), egui::Sense::hover());
                                ui.painter().rect_filled(r, 2.0, t.color);
                                if t.sticky() {
                                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                        if ui
                                            .add(egui::Button::new(RichText::new("✖").color(pal.muted)).frame(false))
                                            .on_hover_text("Dismiss")
                                            .clicked()
                                        {
                                            dismiss = Some(t.id);
                                        }
                                        if ui.add(egui::Button::new(RichText::new("Copy").small().color(pal.muted)).frame(false)).clicked()
                                        {
                                            ui.ctx().copy_text(t.text.clone());
                                        }
                                        ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                            ui.add(egui::Label::new(RichText::new(&t.text).color(pal.text)).wrap().selectable(true));
                                        });
                                    });
                                } else {
                                    ui.add(egui::Label::new(RichText::new(&t.text).color(pal.text)).wrap().selectable(true));
                                }
                            });
                        });
                    ui.add_space(8.0);
                }
            },
        );
        if let Some(id) = dismiss {
            self.toasts.retain(|t| t.id != id);
        }
    }

    pub(crate) fn back_link(&mut self, ui: &mut egui::Ui, pal: &Pal, label: &str, enabled: bool) -> bool {
        ui.add_enabled(enabled, egui::Button::new(RichText::new(format!("⬅  {label}")).color(pal.muted)).frame(false)).clicked()
    }

    pub(crate) fn peer_name(&self) -> String {
        self.peer_info().map(|p| p.name.clone()).unwrap_or_else(|| "the other computer".into())
    }

    /// Keep the free-space figure for the saved download folder fresh (at most every 2 s,
    /// and only while an offer is waiting), measured off the UI thread.
    pub(crate) fn poll_free_space(&mut self) {
        if self.offers.is_empty() || self.free_space_busy {
            return;
        }
        let dir = self.saved.download_dir.clone();
        let fresh = self.free_space.as_ref().is_some_and(|(d, _, at)| *d == dir && at.elapsed() < Duration::from_secs(2));
        if fresh {
            return;
        }
        self.free_space_busy = true;
        let send = self.sender();
        self.rt.spawn_blocking(move || {
            let bytes = tshare_core::node::free_space(&dir);
            send(UiMsg::FreeSpace(dir, bytes));
        });
    }
}
