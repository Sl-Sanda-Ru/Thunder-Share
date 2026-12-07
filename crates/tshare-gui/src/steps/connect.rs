//! ① Connect: link status, firewall card and the list of connected computers.

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::config::NetworkMode;
use tshare_core::netif::NetInterface;

use crate::theme::{self, accent, semibold, Pal, BAD, OK, WARN};
use crate::{App, Step};

impl App {
    pub(crate) fn step_connect(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        theme::hero(
            ui,
            pal,
            "Connect your computers",
            "Plug a Thunderbolt 4/5 or USB4 cable between both PCs and open Thunder Share on each.",
        );

        let tb: Vec<NetInterface> = self.ifaces.iter().filter(|i| i.is_thunderbolt() && i.up).cloned().collect();
        let fallback = self.saved.network_mode == NetworkMode::AllInterfaces;
        theme::card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                if let Some(i) = tb.first() {
                    theme::pulse_dot(ui, OK);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Thunderbolt link active").size(17.0).family(semibold()).color(pal.text));
                        let speed = i
                            .link
                            .as_ref()
                            .and_then(|l| {
                                l.rx_speed
                                    .as_ref()
                                    .map(|s| format!("{s} × {} lane(s)", l.rx_lanes.unwrap_or(1)))
                                    .or(l.reported_bps.map(|b| format!("{:.0} Gb/s reported", b as f64 / 1e9)))
                            })
                            .unwrap_or_default();
                        ui.label(RichText::new(format!("{}  ·  {}  ·  {}", i.name, i.description, speed)).color(pal.muted));
                    });
                } else {
                    theme::pulse_dot(ui, WARN);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Waiting for a Thunderbolt cable…").size(17.0).family(semibold()).color(pal.text));
                        let hint = if fallback {
                            "Ethernet / Wi-Fi fallback is on, so computers on your network are listed too."
                        } else if cfg!(windows) {
                            "Windows 11 adds a \"USB4(TM) P2P Network Adapter\" when the cable connects two PCs."
                        } else {
                            "Linux needs the thunderbolt-net driver; the link appears as thunderbolt0."
                        };
                        ui.label(RichText::new(hint).color(pal.muted));
                    });
                }
            });
        });

        self.firewall_card(ui, pal);
        if let Some(e) = &self.pair_error {
            ui.add_space(8.0);
            theme::note(ui, pal, BAD, e);
        }
        if !self.selection.is_empty() {
            ui.add_space(8.0);
            let n = self.selection.len();
            theme::note(ui, pal, accent(), &format!("{n} item(s) ready to send. Choose a paired computer below to continue."));
        }
        ui.add_space(22.0);
        ui.label(RichText::new("CONNECTED COMPUTERS").size(12.0).family(semibold()).color(pal.muted));
        ui.add_space(8.0);
        let peers = self.peers.clone();
        if peers.is_empty() {
            theme::card(ui, pal, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(18.0).color(accent()));
                    ui.label(RichText::new("Looking for the other computer…").color(pal.muted));
                });
            });
        }
        let sending = self.sending.is_some();
        for p in &peers {
            let selected = self.peer == Some(p.id);
            let mut go = false;
            let mut pair = false;
            let mut speed = false;
            let r = theme::card_selectable(ui, pal, selected, p.id, |ui| {
                ui.horizontal(|ui| {
                    theme::avatar(ui, &p.name, if p.thunderbolt { accent() } else { pal.muted });
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if p.name.is_empty() { "Unnamed computer" } else { &p.name })
                                .size(17.0)
                                .family(semibold())
                                .color(pal.text),
                        );
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            theme::chip(
                                ui,
                                if p.thunderbolt { "⚡ Thunderbolt" } else { "Network" },
                                if p.thunderbolt { accent() } else { pal.muted },
                            );
                            if p.trusted {
                                theme::chip(ui, "Paired", OK);
                            }
                            if p.connected {
                                theme::chip(ui, "Connected", pal.muted);
                            }
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if p.trusted {
                            go = ui.add_enabled(!sending, theme::primary_button("Continue  →")).clicked();
                            speed = theme::secondary(ui, pal, "Test speed").clicked();
                        } else {
                            let pending = self.pair_pending.as_ref().is_some_and(|(id, _)| *id == p.id);
                            pair = ui
                                .add_enabled(self.pair_pending.is_none(), egui::Button::new(if pending { "Connecting…" } else { "Pair" }))
                                .clicked();
                        }
                    });
                });
            });
            let id = p.id;
            if go {
                self.select_peer(id);
                self.step = if self.selection.is_empty() { Step::Select } else { Step::Review };
            } else if speed {
                self.open_speed(id);
            } else if pair {
                self.start_pairing(id);
            } else if r.clicked() && !sending {
                self.select_peer(id);
            }
            ui.add_space(10.0);
        }
    }
}
