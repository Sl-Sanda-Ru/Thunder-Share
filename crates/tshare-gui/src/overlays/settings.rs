//! Settings. Every edit on this page (including the download folder and the theme preview)
//! takes effect only with "Save changes"; "Discard" restores the saved values.

use eframe::egui::{self, RichText};
use tshare_core::config::{NetworkMode, Theme};
use tshare_core::pathsafe::ConflictPolicy;

use crate::pickers::Purpose;
use crate::theme::{self, accent, semibold, Pal};
use crate::{App, Confirm, Overlay, SaveKind};

impl App {
    pub(crate) fn settings_page(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        if self.back_link(ui, pal, "Back", true) {
            self.set_overlay(Overlay::None);
        }
        ui.label(RichText::new("Settings").size(26.0).family(semibold()).color(pal.text));
        ui.add_space(10.0);
        let mut save = false;
        let mut discard = false;
        if self.settings_edit != self.saved {
            self.save_bar(ui, pal, &mut save, &mut discard, true);
            ui.add_space(12.0);
        }
        let mut pick_dir = false;
        let can_pick = !self.picker_open;
        let s = &mut self.settings_edit;

        theme::section(ui, pal, "General", |ui| {
            theme::row(ui, pal, "Computer name", "Shown to the other computer", |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut s.device_name).desired_width(220.0).margin(egui::Margin::symmetric(10, 6)));
                // Enter in the name field saves, like the "Save changes" button.
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
            });
            let dir = s.download_dir.display().to_string();
            theme::row(ui, pal, "Save received files to", &dir, |ui| {
                pick_dir = ui.add_enabled(can_pick, egui::Button::new("Change…")).clicked();
            });
            theme::row(ui, pal, "When a file already exists", "", |ui| {
                egui::ComboBox::from_id_salt("conflict")
                    .selected_text(match s.conflict_policy {
                        ConflictPolicy::Rename => "Keep both",
                        ConflictPolicy::Overwrite => "Replace",
                        ConflictPolicy::Skip => "Skip",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.conflict_policy, ConflictPolicy::Rename, "Keep both");
                        ui.selectable_value(&mut s.conflict_policy, ConflictPolicy::Overwrite, "Replace");
                        ui.selectable_value(&mut s.conflict_policy, ConflictPolicy::Skip, "Skip");
                    });
            });
        });

        theme::section(ui, pal, "Pairing & security", |ui| {
            let label = "Pair automatically over Thunderbolt";
            theme::row(ui, pal, label, "Trust a computer as soon as it connects with a cable", |ui| {
                theme::toggle(ui, &mut s.auto_pair, label);
            });
            let label = "…also over Ethernet / Wi-Fi";
            theme::row(ui, pal, label, "Insecure on shared networks", |ui| {
                ui.add_enabled_ui(s.auto_pair, |ui| {
                    theme::toggle(ui, &mut s.auto_pair_any_network, "Pair automatically over Ethernet / Wi-Fi")
                });
            });
            let label = "Accept files automatically";
            theme::row(ui, pal, label, "From paired computers, without asking", |ui| {
                theme::toggle(ui, &mut s.auto_accept_trusted, label);
            });
            let mut eth = s.network_mode == NetworkMode::AllInterfaces;
            let label = "Use Ethernet / Wi-Fi as fallback";
            theme::row(ui, pal, label, "Otherwise only Thunderbolt / USB4 links are used", |ui| {
                theme::toggle(ui, &mut eth, label);
            });
            s.network_mode = if eth { NetworkMode::AllInterfaces } else { NetworkMode::ThunderboltOnly };
        });
        theme::section(ui, pal, "Transfers", |ui| {
            theme::row(ui, pal, "Parallel streams", "4 is best on most links", |ui| {
                ui.add(egui::Slider::new(&mut s.streams, 1..=16));
            });
            let mut kib = s.block_size / 1024;
            theme::row(ui, pal, "Block size", "", |ui| {
                egui::ComboBox::from_id_salt("bs").selected_text(format!("{} MiB", kib as f32 / 1024.0)).show_ui(ui, |ui| {
                    for k in [256u32, 1024, 2048, 4096, 8192, 16384] {
                        ui.selectable_value(&mut kib, k, format!("{} MiB", k as f32 / 1024.0));
                    }
                });
            });
            s.block_size = kib * 1024;
            for (label, desc, value) in [
                ("Resume automatically", "After the cable is unplugged or an app restarts", &mut s.auto_resume),
                ("Verify received files", "Re-read every file after writing (slower)", &mut s.verify_after_write),
                ("Flush to disk", "fsync each file before completing", &mut s.fsync_files),
                ("Include hidden files", "When sending folders", &mut s.include_hidden),
            ] {
                theme::row(ui, pal, label, desc, |ui| {
                    theme::toggle(ui, value, label);
                });
            }
        });

        theme::section(ui, pal, "Appearance", |ui| {
            theme::row(ui, pal, "Theme", "Previewed here; kept when you save", |ui| {
                ui.selectable_value(&mut s.theme, Theme::System, "System");
                ui.selectable_value(&mut s.theme, Theme::Light, "Light");
                ui.selectable_value(&mut s.theme, Theme::Dark, "Dark");
            });
            let label = "Notifications";
            theme::row(ui, pal, label, "System notifications for transfers", |ui| {
                theme::toggle(ui, &mut s.notifications, label);
            });
        });

        if pick_dir {
            self.request_pick(Purpose::DownloadDir);
        }
        self.firewall_card(ui, pal);
        ui.add_space(6.0);
        self.save_bar(ui, pal, &mut save, &mut discard, false);
        if save && self.settings_edit != self.saved && !self.settings_saving {
            let s = self.settings_edit.clone();
            self.save_settings(s, SaveKind::Page);
        }
        if discard {
            self.settings_edit = self.saved.clone();
        }
        let Some(n) = self.node.clone() else { return };
        ui.add_space(18.0);
        let mut forget = None;
        theme::section(ui, pal, "Paired computers", |ui| {
            if self.trusted.is_empty() {
                ui.label(RichText::new("None yet.").color(pal.muted));
            }
            for t in &self.trusted {
                theme::row(ui, pal, &t.name, &t.id.short(), |ui| {
                    if ui.button("Forget").clicked() {
                        forget = Some(Confirm::Forget(t.id, t.name.clone()));
                    }
                });
            }
        });
        if forget.is_some() {
            self.confirm = forget;
        }
        ui.label(RichText::new(format!("This computer: {}", n.device_id().short())).small().color(pal.muted));
        ui.label(RichText::new(format!("Configuration: {}", n.paths().config_dir.display())).small().color(pal.muted));
    }

    /// "Save changes" / "Discard", with a reminder when edits are pending.
    fn save_bar(&self, ui: &mut egui::Ui, pal: &Pal, save: &mut bool, discard: &mut bool, top: bool) {
        let dirty = self.settings_edit != self.saved;
        ui.horizontal(|ui| {
            *save |= ui.add_enabled(dirty && !self.settings_saving, theme::primary_button("Save changes")).clicked();
            if dirty {
                *discard |= ui.add_enabled(!self.settings_saving, |ui: &mut egui::Ui| theme::secondary(ui, pal, "Discard")).clicked();
                if self.settings_saving {
                    ui.spinner();
                } else if top {
                    ui.label(RichText::new("Unsaved changes take effect when you save them.").color(accent()));
                }
            }
        });
    }
}
