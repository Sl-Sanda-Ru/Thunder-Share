//! Activity: every running and recent transfer.

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::util::{fmt_bytes, fmt_rate};
use tshare_core::{Direction, TransferState};

use crate::theme::{self, accent, semibold, Pal, OK, WARN};
use crate::{App, Overlay, Step};

impl App {
    pub(crate) fn activity_page(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        if self.back_link(ui, pal, "Back", true) {
            self.set_overlay(Overlay::None);
        }
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Activity").size(26.0).family(semibold()).color(pal.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clear = theme::secondary(ui, pal, "Clear finished").clicked();
            });
        });
        if clear {
            self.blocking(|n| {
                n.clear_finished();
                None
            });
            self.snapshot_dirty = true;
        }
        ui.add_space(10.0);
        let list = self.transfers.clone();
        if list.is_empty() {
            theme::card(ui, pal, |ui| {
                ui.label(RichText::new("No transfers yet.").color(pal.muted));
            });
        }
        for t in list {
            let mut cancel = false;
            let mut open = false;
            let awaiting = t.direction == Direction::Incoming && t.state == TransferState::AwaitingApproval;
            theme::card(ui, pal, |ui| {
                ui.horizontal(|ui| {
                    let arrow = if t.direction == Direction::Outgoing { "⬆" } else { "⬇" };
                    ui.label(RichText::new(arrow).size(20.0).color(accent()));
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(t.preview.iter().take(2).cloned().collect::<Vec<_>>().join(", "))
                                .family(semibold())
                                .color(pal.text),
                        );
                        let dir = if t.direction == Direction::Outgoing { "to" } else { "from" };
                        ui.label(RichText::new(format!("{dir} {}  ·  {}", t.peer_name, t.state.label())).color(if awaiting {
                            WARN
                        } else {
                            pal.muted
                        }));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if awaiting {
                            open = theme::primary(ui, "Answer…").clicked();
                        } else if !t.state.is_finished() {
                            cancel = ui.add(egui::Button::new("✖").frame(false)).on_hover_text("Cancel").clicked();
                            open = theme::secondary(ui, pal, "Open").clicked();
                        }
                    });
                });
                let frac = if t.total_bytes > 0 { t.done_bytes as f32 / t.total_bytes as f32 } else { 1.0 };
                ui.add_space(8.0);
                theme::bar(ui, pal, frac, if t.state == TransferState::Completed { OK } else { accent() });
                let rate = if matches!(t.state, TransferState::Active) { fmt_rate(t.rate) } else { String::new() };
                ui.label(
                    RichText::new(format!("{} / {}   {rate}", fmt_bytes(t.done_bytes), fmt_bytes(t.total_bytes))).small().color(pal.muted),
                );
            });
            let id = t.id;
            if cancel {
                self.act("Cancel", move |n| async move { n.cancel(id).await.map(|_| String::new()).map_err(|e| e.to_string()) });
            }
            if open {
                self.taken_over.insert(id);
                self.active = Some(id);
                self.step = Step::Transfer;
                self.set_overlay(Overlay::None);
            }
            ui.add_space(8.0);
        }
    }
}
