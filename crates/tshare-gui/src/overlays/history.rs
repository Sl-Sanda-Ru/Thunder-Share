//! History: finished transfers, newest first.

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::util::{fmt_bytes, fmt_rate};

use crate::theme::{self, semibold, Pal, OK, WARN};
use crate::util::ago;
use crate::{App, Confirm, Overlay};

impl App {
    pub(crate) fn history_page(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        if self.back_link(ui, pal, "Back", true) {
            self.set_overlay(Overlay::None);
        }
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("History").size(26.0).family(semibold()).color(pal.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clear = ui.add_enabled_ui(!self.history.is_empty(), |ui| theme::secondary(ui, pal, "Clear")).inner.clicked();
            });
        });
        if clear {
            self.confirm = Some(Confirm::ClearHistory);
        }
        ui.add_space(10.0);
        // `self.history` is a cached copy, refreshed at most every 2 s (see `App::refresh`).
        if self.history.is_empty() {
            theme::card(ui, pal, |ui| {
                ui.label(RichText::new("Nothing here yet.").color(pal.muted));
            });
        }
        for e in self.history.iter().rev().take(200) {
            theme::card(ui, pal, |ui| {
                ui.horizontal(|ui| {
                    let ok = e.outcome == tshare_core::history::Outcome::Completed;
                    let out = e.direction == tshare_core::history::Direction::Outgoing;
                    ui.label(RichText::new(if out { "⬆" } else { "⬇" }).size(18.0).color(if ok { OK } else { WARN }));
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!("{}  ·  {} files  ·  {}", e.peer_name, e.files, fmt_bytes(e.bytes)))
                                .family(semibold())
                                .color(pal.text),
                        );
                        ui.label(
                            RichText::new(format!("{}  ·  {}  ·  {}", ago(e.finished_ms), e.message, fmt_rate(e.avg_rate)))
                                .color(pal.muted),
                        )
                        .on_hover_text(&e.location);
                    });
                });
            });
            ui.add_space(6.0);
        }
    }
}
