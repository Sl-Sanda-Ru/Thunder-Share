//! ④ Transfer: live progress of one transfer, or Accept/Decline for an incoming offer.

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::util::{fmt_bytes, fmt_duration, fmt_rate};
use tshare_core::{Direction, TransferState};

use crate::theme::{self, accent, semibold, Pal, WARN};
use crate::App;

impl App {
    pub(crate) fn step_transfer(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        let Some(t) = self.active.and_then(|id| self.transfers.iter().find(|t| t.id == id)).cloned() else { return };
        let title = if t.direction == Direction::Outgoing {
            format!("Sending to {}", t.peer_name)
        } else {
            format!("Receiving from {}", t.peer_name)
        };
        theme::hero(ui, pal, &title, &t.state.label());
        if t.direction == Direction::Incoming && t.state == TransferState::AwaitingApproval {
            let mut action = None;
            theme::card(ui, pal, |ui| action = self.offer_body(ui, pal, &t, false));
            if let Some(a) = action {
                self.offer_action(&t, a);
            }
            ui.add_space(16.0);
            if ui.add(egui::Button::new(RichText::new("Decide later").color(pal.muted)).frame(false)).clicked() {
                // Back to where the wizard was; the offer stays in Activity.
                self.offers_later.insert(t.id);
                self.leave_transfer_page();
            }
            return;
        }
        theme::card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                let frac = if t.total_bytes > 0 { t.done_bytes as f32 / t.total_bytes as f32 } else { 0.0 };
                let col = match t.state {
                    TransferState::Paused { .. } | TransferState::Interrupted => WARN,
                    _ => accent(),
                };
                theme::ring(ui, pal, frac, 180.0, col, &format!("{:.0}%", frac * 100.0));
                ui.add_space(28.0);
                ui.vertical(|ui| {
                    ui.add_space(16.0);
                    let speed = if matches!(t.state, TransferState::Active) { fmt_rate(t.rate) } else { "—".into() };
                    ui.label(RichText::new(speed).size(26.0).family(semibold()).color(pal.text));
                    ui.label(RichText::new("current speed").color(pal.muted));
                    ui.add_space(12.0);
                    egui::Grid::new("tstats").num_columns(2).spacing([18.0, 6.0]).show(ui, |ui| {
                        ui.label(RichText::new("Transferred").color(pal.muted));
                        ui.label(RichText::new(format!("{} of {}", fmt_bytes(t.done_bytes), fmt_bytes(t.total_bytes))).color(pal.text));
                        ui.end_row();
                        ui.label(RichText::new("Files").color(pal.muted));
                        ui.label(RichText::new(format!("{} of {}", t.done_files, t.total_files)).color(pal.text));
                        ui.end_row();
                        ui.label(RichText::new("Time left").color(pal.muted));
                        let elapsed = (tshare_core::util::now_unix_ms().saturating_sub(t.started_ms) as f64 / 1000.0).max(1.0);
                        let avg = t.done_bytes as f64 / elapsed;
                        let basis = if t.rate > 0.0 { 0.5 * t.rate + 0.5 * avg } else { avg };
                        let eta = if matches!(t.state, TransferState::Active) {
                            tshare_core::util::eta(t.total_bytes.saturating_sub(t.done_bytes), basis)
                        } else {
                            None
                        };
                        ui.label(RichText::new(eta.map(fmt_duration).unwrap_or_else(|| "—".into())).color(pal.text));
                        ui.end_row();
                    });
                });
            });
            if let Some(h) = self.speed_hist.get(&t.id) {
                if h.len() > 2 {
                    ui.add_space(12.0);
                    theme::sparkline(ui, pal, h, 64.0);
                }
            }
            if !t.current.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(&t.current).small().color(pal.muted));
            }
        });
        ui.add_space(16.0);
        let id = t.id;
        ui.horizontal(|ui| {
            match &t.state {
                TransferState::Paused { local: true, .. } => {
                    if theme::primary(ui, "▶  Resume").clicked() {
                        self.act("Resume", move |n| async move { n.resume(id).await.map(|_| String::new()).map_err(|e| e.to_string()) });
                    }
                }
                TransferState::Active | TransferState::Paused { .. } if theme::secondary(ui, pal, "⏸  Pause").clicked() => {
                    self.act("Pause", move |n| async move { n.pause(id).await.map(|_| String::new()).map_err(|e| e.to_string()) });
                }
                _ => {}
            }
            if theme::danger(ui, pal, "Cancel").clicked() {
                self.act("Cancel", move |n| async move { n.cancel(id).await.map(|_| String::new()).map_err(|e| e.to_string()) });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Continue in background").color(pal.muted)).frame(false)).clicked() {
                    self.reset_wizard(true);
                }
            });
        });
        if t.state == TransferState::Interrupted {
            ui.add_space(12.0);
            theme::note(ui, pal, WARN, "The connection was lost. The transfer resumes automatically when the cable is back.");
        }
    }
}
