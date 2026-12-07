//! ② Choose: drop zone and file/folder pickers.

use eframe::egui::{self, RichText};

use crate::pickers::Purpose;
use crate::theme::{self, accent, semibold, Pal};
use crate::{App, Step};

impl App {
    pub(crate) fn step_select(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        if self.back_link(ui, pal, "Computers", true) {
            self.step = Step::Connect;
        }
        let name = self.peer_name();
        theme::hero(
            ui,
            pal,
            &format!("What should we send to {name}?"),
            "Drop files or folders anywhere in this window, or pick them below.",
        );
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let mut pick_files = false;
        let mut pick_folder = false;
        let can_pick = !self.picker_open;
        theme::drop_zone(ui, pal, hovering, 260.0, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(36.0);
                theme::badge(ui, accent(), "⬆", 64.0);
                ui.add_space(12.0);
                ui.label(RichText::new("Drag & drop files or folders").size(19.0).family(semibold()).color(pal.text));
                ui.label(RichText::new("Any size — whole folders and 100 GB+ files are fine").color(pal.muted));
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    let w = 2.0 * 160.0 + 12.0;
                    ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                    pick_files = ui.add_enabled(can_pick, theme::primary_button("Choose files")).clicked();
                    pick_folder = ui.add_enabled_ui(can_pick, |ui| theme::secondary(ui, pal, "Choose folder")).inner.clicked();
                });
            });
        });
        if pick_files {
            self.request_pick(Purpose::SendFiles);
        }
        if pick_folder {
            self.request_pick(Purpose::SendFolders);
        }
        if !self.selection.is_empty() {
            ui.add_space(12.0);
            if theme::secondary(ui, pal, &format!("Review {} item(s)  →", self.selection.len())).clicked() {
                self.step = Step::Review;
            }
        }
    }
}
