//! ③ Review: who sends what to whom, then "Send now".

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::util::fmt_bytes;

use crate::theme::{self, accent, semibold, Pal, BAD};
use crate::{App, Step};

impl App {
    pub(crate) fn step_review(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        // While a send is starting, nothing that changes what or where we send is enabled.
        let busy = self.sending.is_some();
        if self.back_link(ui, pal, "Choose files", !busy) {
            self.step = Step::Select;
        }
        theme::hero(ui, pal, "Ready to send", "Check what is going where, then start the transfer.");
        let name = self.peer_name();
        let tb = self.peer_info().is_some_and(|p| p.thunderbolt);
        let me = self.saved.device_name.clone();
        theme::card(ui, pal, |ui| {
            ui.columns(3, |c| {
                c[0].vertical_centered(|ui| {
                    theme::avatar(ui, &me, pal.muted);
                    ui.label(RichText::new(&me).family(semibold()).color(pal.text));
                    ui.label(RichText::new("This computer").small().color(pal.muted));
                });
                c[1].vertical_centered(|ui| {
                    ui.add_space(10.0);
                    ui.label(RichText::new(if tb { "⚡" } else { "→" }).size(26.0).color(accent()));
                    ui.label(RichText::new(if tb { "Thunderbolt" } else { "Network" }).small().color(pal.muted));
                });
                c[2].vertical_centered(|ui| {
                    theme::avatar(ui, &name, accent());
                    ui.label(RichText::new(&name).family(semibold()).color(pal.text));
                    ui.label(RichText::new("Receiver").small().color(pal.muted));
                });
            });
        });
        ui.add_space(12.0);
        let stats = &self.sel_stats;
        let mut remove: Option<usize> = None;
        theme::card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Selected items").size(15.0).family(semibold()).color(pal.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if stats.ready {
                        ui.label(RichText::new(format!("{} files  ·  {}", stats.files, fmt_bytes(stats.bytes))).color(pal.muted));
                    } else {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Calculating size…").color(pal.muted));
                    }
                });
            });
            ui.add_space(8.0);
            for (i, p) in self.selection.iter().enumerate().take(12) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if stats.dirs.contains(p) { "📁" } else { "📄" }).size(16.0));
                    ui.label(RichText::new(p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).color(pal.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new(RichText::new("✖").color(pal.muted)).frame(false))
                            .on_hover_text("Remove")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                        let parent = p.parent().map(|x| x.display().to_string()).unwrap_or_default();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(parent).small().color(pal.muted)).truncate());
                        });
                    });
                });
            }
            if self.selection.len() > 12 {
                ui.label(RichText::new(format!("…and {} more", self.selection.len() - 12)).color(pal.muted));
            }
            if let Some(e) = &stats.error {
                ui.colored_label(BAD, e);
            }
        });
        let can = self.sel_stats.error.is_none() && !self.selection.is_empty() && !busy;
        if let Some(i) = remove {
            self.selection.remove(i);
            self.recompute_stats();
            if self.selection.is_empty() {
                self.step = Step::Select;
            }
        }
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if ui.add_enabled_ui(!busy, |ui| theme::secondary(ui, pal, "Add more")).inner.clicked() {
                self.step = Step::Select;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(can, theme::primary_button(if busy { "Starting…" } else { "Send now  ⚡" })).clicked() {
                    self.start_send();
                }
            });
        });
    }
}
