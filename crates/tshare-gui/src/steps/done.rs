//! ⑤ Done: summary of the finished transfer.

use eframe::egui::{self, RichText};
use tshare_core::util::{fmt_bytes, fmt_rate};
use tshare_core::{Direction, TransferState};

use crate::theme::{self, semibold, Pal, BAD, OK, WARN};
use crate::util::{fmt_elapsed, open_path};
use crate::App;

impl App {
    pub(crate) fn step_done(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        let Some(t) = self.active.and_then(|id| self.transfers.iter().find(|t| t.id == id)).cloned() else {
            self.reset_wizard(true);
            return;
        };
        let ok = t.state == TransferState::Completed;
        ui.vertical_centered(|ui| {
            ui.add_space(26.0);
            theme::badge(ui, if ok { OK } else { BAD }, if ok { "✔" } else { "✖" }, 96.0);
            ui.add_space(14.0);
            ui.label(
                RichText::new(if ok { "Transfer complete" } else { "Transfer did not finish" })
                    .size(28.0)
                    .family(semibold())
                    .color(pal.text),
            );
            ui.label(RichText::new(t.state.label()).color(pal.muted));
        });
        ui.add_space(20.0);
        theme::card(ui, pal, |ui| {
            // History is cached and refreshed when a transfer finishes (see `App::refresh`).
            let hex = t.id.to_hex();
            let hist = self.history.iter().rev().find(|h| h.transfer == hex);
            let hist_rate = hist.map(|h| h.avg_rate);
            let took = hist.map(|h| h.finished_ms.saturating_sub(h.started_ms));
            egui::Grid::new("donestats").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                for (k, v) in [
                    ("Computer", t.peer_name.clone()),
                    ("Files", format!("{} of {}", t.done_files, t.total_files)),
                    ("Size", fmt_bytes(t.total_bytes)),
                    ("Time taken", took.map(fmt_elapsed).unwrap_or_else(|| "—".into())),
                    (
                        "Average speed",
                        match hist_rate {
                            Some(r) if ok && r > 0.0 => fmt_rate(r),
                            _ => "—".into(),
                        },
                    ),
                    ("Location", t.location.clone()),
                ] {
                    ui.label(RichText::new(k).color(pal.muted));
                    ui.add(egui::Label::new(RichText::new(v).color(pal.text)).selectable(true));
                    ui.end_row();
                }
            });
            if !t.errors.is_empty() {
                ui.add_space(8.0);
                egui::CollapsingHeader::new(RichText::new(format!("{} message(s)", t.errors.len())).color(WARN)).show(ui, |ui| {
                    for e in t.errors.iter().take(50) {
                        ui.add(egui::Label::new(RichText::new(e).small()).selectable(true));
                    }
                });
            }
        });
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if t.direction == Direction::Outgoing {
                if theme::primary(ui, "Send more files").clicked() {
                    self.reset_wizard(true);
                }
            } else if theme::primary(ui, "Open folder").clicked() {
                open_path(&t.location);
            }
            if theme::secondary(ui, pal, "Back to computers").clicked() {
                self.reset_wizard(false);
            }
        });
    }
}
