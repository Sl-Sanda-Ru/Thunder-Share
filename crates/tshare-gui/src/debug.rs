//! Developer screenshot hook, compiled only with the `screenshot` cargo feature:
//!
//! ```sh
//! TSHARE_SCREENSHOT=/tmp/shot.rgba TSHARE_SCREENSHOT_STEP=review TSHARE_SCREENSHOT_FILES=/etc/hosts \
//!     cargo run -p tshare-gui --features screenshot
//! ```
//!
//! Writes the window as raw RGBA (u32 LE width, u32 LE height, pixels) and exits.
//! `TSHARE_SCREENSHOT_STEP`: connect | select | review | send | speed | settings | settings-dirty |
//! history | activity | confirm, optionally with a `-light` suffix. `send` really sends the files to the first
//! computer found, which is why release builds never contain this hook.

/// True while the screenshot hook drives the app (background checks such as the firewall
/// probe are skipped so they cannot change the picture).
pub fn active() -> bool {
    cfg!(feature = "screenshot") && std::env::var_os("TSHARE_SCREENSHOT").is_some()
}

#[cfg(feature = "screenshot")]
pub use hook::Shot;

#[cfg(feature = "screenshot")]
mod hook {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use eframe::egui;
    use tshare_core::config::Theme;

    use crate::{App, Overlay, Step};

    #[derive(Default)]
    pub struct Shot {
        path: Option<PathBuf>,
        frames: u32,
        t0: Option<Instant>,
        requested: bool,
    }

    impl Shot {
        pub fn from_env() -> Shot {
            Shot { path: std::env::var_os("TSHARE_SCREENSHOT").map(PathBuf::from), ..Default::default() }
        }
    }

    impl App {
        pub(crate) fn screenshot_hook(&mut self, ctx: &egui::Context) {
            let Some(path) = self.shot.path.clone() else { return };
            self.shot.frames += 1;
            let frames = self.shot.frames;
            let step = std::env::var("TSHARE_SCREENSHOT_STEP").unwrap_or_default();
            if frames == 2 {
                self.shot.t0 = Some(Instant::now());
                if let Ok(files) = std::env::var("TSHARE_SCREENSHOT_FILES") {
                    self.selection = std::env::split_paths(&files).filter(|p| !p.as_os_str().is_empty()).collect();
                    self.recompute_stats();
                }
                if step.ends_with("light") {
                    self.saved.theme = Theme::Light;
                    self.settings_edit.theme = Theme::Light;
                }
            }
            if frames > 2 && !self.shot.requested {
                match step.trim_end_matches("-light") {
                    "select" | "review" if self.peer.is_none() && !self.peers.is_empty() => {
                        self.peer = self.peers.first().map(|p| p.id);
                        self.step = if step.starts_with("select") { Step::Select } else { Step::Review };
                    }
                    "settings" => self.overlay = Overlay::Settings,
                    "history" => self.overlay = Overlay::History,
                    "activity" => self.overlay = Overlay::Activity,
                    "settings-dirty" if self.settings_edit == self.saved => {
                        self.overlay = Overlay::Settings;
                        self.settings_edit.device_name.push_str(" (edited)");
                    }
                    "confirm" if self.confirm.is_none() && self.toasts.is_empty() => {
                        self.overlay = Overlay::History;
                        self.confirm = Some(crate::Confirm::ClearHistory);
                        self.toast("Example error: the other computer refused the connection (os error 111)", crate::theme::BAD);
                        self.toast("Example notice", crate::theme::OK);
                    }
                    "speed" if self.overlay != Overlay::Speed => {
                        if let Some(p) = self.peers.iter().find(|p| p.trusted).map(|p| p.id) {
                            self.open_speed(p);
                            self.run_speed();
                        }
                    }
                    "send" => {
                        if self.peer.is_none() {
                            self.peer = self.peers.first().map(|p| p.id);
                            self.step = Step::Review;
                        }
                        if self.peer.is_some()
                            && self.sel_stats.ready
                            && self.sending.is_none()
                            && self.active.is_none()
                            && self.step == Step::Review
                        {
                            self.start_send();
                        }
                    }
                    _ => {}
                }
            }
            let delay = std::env::var("TSHARE_SCREENSHOT_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3500);
            if !self.shot.requested && self.shot.t0.is_some_and(|t| t.elapsed() > Duration::from_millis(delay)) {
                self.shot.requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
            }
            let shot = ctx.input(|i| {
                i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(img) = shot {
                let mut out = Vec::with_capacity(8 + img.pixels.len() * 4);
                out.extend_from_slice(&(img.size[0] as u32).to_le_bytes());
                out.extend_from_slice(&(img.size[1] as u32).to_le_bytes());
                for p in &img.pixels {
                    out.extend_from_slice(&p.to_array());
                }
                let _ = std::fs::write(&path, out);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            // The hook polls a clock, so it keeps frames coming until the picture is taken.
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}
