//! Link speed test (memory to memory, both directions).

use std::collections::VecDeque;

use eframe::egui::{self, Align, Layout, RichText};
use tshare_core::util::fmt_rate;
use tshare_core::DeviceId;

use crate::theme::{self, accent, semibold, Pal, BAD, OK};
use crate::{App, Overlay, SpeedUi};

impl App {
    pub(crate) fn open_speed(&mut self, peer: DeviceId) {
        if self.speed.as_ref().is_none_or(|s| s.peer != peer && !s.running()) {
            self.speed = Some(SpeedUi {
                peer,
                seconds: 5,
                phase: None,
                bps: 0.0,
                progress: 0.0,
                up_hist: VecDeque::new(),
                down_hist: VecDeque::new(),
                result: None,
                error: None,
                job: None,
            });
        }
        self.set_overlay(Overlay::Speed);
    }

    pub(crate) fn run_speed(&mut self) {
        let job = self.pending();
        let (Some(node), Some(sp)) = (self.node.clone(), self.speed.as_mut()) else { return };
        if sp.running() {
            return;
        }
        sp.result = None;
        sp.error = None;
        sp.phase = None;
        sp.bps = 0.0;
        sp.progress = 0.0;
        sp.up_hist.clear();
        sp.down_hist.clear();
        sp.job = Some(job.clone());
        let (peer, secs, streams) = (sp.peer, sp.seconds, self.saved.streams);
        self.rt.spawn(async move {
            job.set(node.speed_test(peer, secs, streams).await.map_err(|e| e.to_string()));
        });
    }

    pub(crate) fn speed_page(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        use tshare_core::speedtest::SpeedPhase;
        if self.back_link(ui, pal, "Back", true) {
            self.set_overlay(Overlay::None);
        }
        let Some(peer) = self.speed.as_ref().map(|s| s.peer) else { return };
        let name = self.peers.iter().find(|p| p.id == peer).map(|p| p.name.clone()).unwrap_or_else(|| "the other computer".into());
        theme::hero(
            ui,
            pal,
            "Link speed test",
            &format!("Measures the connection to {name} in both directions, memory to memory (no disk)."),
        );
        let link = self.peers.iter().find(|p| p.id == peer).and_then(|p| p.link.clone());
        let tb = self.peers.iter().find(|p| p.id == peer).is_some_and(|p| p.thunderbolt);
        let mut start = false;
        let Some(sp) = self.speed.as_mut() else { return };
        let running = sp.running();
        theme::card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                let (label, frac, col) = match (running, sp.phase) {
                    (true, Some(SpeedPhase::Upload)) => ("Upload", sp.progress, accent()),
                    (true, Some(SpeedPhase::Download)) => ("Download", sp.progress, OK),
                    (true, _) => ("Latency", 0.0, accent()),
                    (false, _) if sp.result.is_some() => ("Done", 1.0, OK),
                    _ => ("Ready", 0.0, accent()),
                };
                let gbps = sp.bps * 8.0 / 1e9;
                let center = if running && sp.bps > 0.0 {
                    format!("{gbps:.1}")
                } else if let Some(r) = &sp.result {
                    format!("{:.1}", r.upload_bps.max(r.download_bps) * 8.0 / 1e9)
                } else {
                    "—".into()
                };
                theme::ring(ui, pal, frac, 190.0, col, &center);
                ui.add_space(26.0);
                ui.vertical(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(label).size(24.0).family(semibold()).color(pal.text));
                    ui.label(RichText::new("Gbit/s (ring centre)").color(pal.muted));
                    ui.add_space(10.0);
                    if let Some(l) = &link {
                        if let Some(rx) = &l.rx_speed {
                            ui.label(RichText::new(format!("Link: {rx} × {} lane(s)", l.rx_lanes.unwrap_or(1))).color(pal.muted));
                        } else if let Some(b) = l.reported_bps {
                            ui.label(RichText::new(format!("Adapter reports {:.0} Gb/s", b as f64 / 1e9)).color(pal.muted));
                        }
                    }
                    ui.label(RichText::new(if tb { "⚡ Thunderbolt / USB4" } else { "Network (fallback)" }).color(pal.muted));
                });
            });
            if sp.up_hist.len() > 1 || sp.down_hist.len() > 1 {
                ui.add_space(10.0);
                let h = if sp.down_hist.len() > 1 { &sp.down_hist } else { &sp.up_hist };
                theme::sparkline(ui, pal, h, 56.0);
            }
        });
        ui.add_space(12.0);
        theme::card(ui, pal, |ui| {
            ui.columns(3, |c| {
                let r = sp.result;
                for (i, (k, v)) in [
                    ("Upload", r.map(|r| fmt_rate(r.upload_bps))),
                    ("Download", r.map(|r| fmt_rate(r.download_bps))),
                    ("Latency", r.map(|r| format!("{:.2} ms", r.latency_ms))),
                ]
                .into_iter()
                .enumerate()
                {
                    c[i].vertical_centered(|ui| {
                        ui.label(RichText::new(k).color(pal.muted));
                        ui.label(RichText::new(v.unwrap_or_else(|| "—".into())).size(17.0).family(semibold()).color(pal.text));
                    });
                }
            });
        });
        if let Some(e) = &sp.error {
            ui.add_space(10.0);
            theme::note(ui, pal, BAD, e);
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Duration").color(pal.muted));
            for s in [3u32, 5, 10] {
                ui.add_enabled_ui(!running, |ui| ui.selectable_value(&mut sp.seconds, s, format!("{s} s")));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if running {
                    "Testing…"
                } else if sp.result.is_some() {
                    "Run again"
                } else {
                    "Start test"
                };
                start = ui.add_enabled(!running, theme::primary_button(label)).clicked();
            });
        });
        ui.add_space(8.0);
        ui.label(RichText::new("File transfers can be slower than this if a disk is slower than the link.").small().color(pal.muted));
        if start {
            self.run_speed();
        }
    }
}
