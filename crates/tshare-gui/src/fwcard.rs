//! Windows Firewall status card and the schedule of its (non-elevated) background checks.
//!
//! Checks run at startup, when the window regains focus (at most once a minute), after a
//! pairing or connection failure, on "Check again", and every 5 minutes otherwise. Never
//! while the window is minimised. A background check keeps showing the last known status
//! and error until it finishes, so the card does not flicker.

use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use crate::firewall::{self, Status};
use crate::pending::Pending;
use crate::theme::{self, semibold, Pal, BAD, OK, WARN};
use crate::App;

const PERIOD: Duration = Duration::from_secs(300);
const ON_FOCUS: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FwCheck {
    Background,
    User,
    Repair,
}

pub struct FwState {
    /// Last known status; kept while a new check runs.
    pub status: Status,
    pub job: Option<Pending<(Status, Option<String>)>>,
    pub kind: FwCheck,
    pub error: Option<String>,
    pub last_check: Option<Instant>,
    /// Check at the next opportunity (set after a pairing or connection failure).
    pub force: bool,
}

impl Default for FwState {
    fn default() -> Self {
        FwState {
            status: if cfg!(windows) { Status::Checking } else { Status::Unsupported },
            job: None,
            kind: FwCheck::Background,
            error: None,
            last_check: None,
            force: false,
        }
    }
}

/// Whether a background check is due.
pub fn check_due(last: Option<Instant>, force: bool, focus_gained: bool) -> bool {
    match last {
        None => true,
        Some(t) => force || t.elapsed() >= PERIOD || (focus_gained && t.elapsed() >= ON_FOCUS),
    }
}

impl App {
    pub(crate) fn poll_firewall(&mut self) {
        if !cfg!(windows) || self.fw.job.is_some() || self.minimized || crate::debug::active() {
            return;
        }
        if check_due(self.fw.last_check, self.fw.force, self.focus_gained) {
            self.start_firewall(FwCheck::Background);
        }
    }

    pub(crate) fn start_firewall(&mut self, kind: FwCheck) {
        if self.fw.job.is_some() || !cfg!(windows) {
            return;
        }
        self.fw.kind = kind;
        self.fw.force = false;
        if kind != FwCheck::Background {
            self.fw.error = None;
        }
        self.fw.last_check = Some(Instant::now());
        let (tcp, udp) = self.fw_ports;
        let job = self.pending();
        self.fw.job = Some(job.clone());
        std::thread::spawn(move || {
            let error = if kind == FwCheck::Repair { firewall::allow(tcp, udp).err() } else { None };
            // Always query the effective rules again, including after UAC cancellation or partial failure.
            job.set((firewall::check(tcp, udp), error));
        });
    }

    pub(crate) fn firewall_result(&mut self) {
        let Some((status, error)) = self.fw.job.as_ref().and_then(|j| j.take()) else { return };
        self.fw.job = None;
        self.fw.last_check = Some(Instant::now());
        match self.fw.kind {
            FwCheck::Repair if error.is_none() => {
                if status == Status::Ready {
                    self.toast("Firewall rules applied. Try pairing again.", OK);
                } else {
                    self.toast("Firewall still needs attention. Check the status on the Connect page.", WARN);
                }
            }
            FwCheck::User => match &status {
                Status::Ready => self.toast("Windows Firewall allows Thunder Share on the networks in use.", OK),
                Status::Unknown(e) => self.toast(format!("Windows Firewall status unavailable: {e}"), BAD),
                _ => {}
            },
            _ => {}
        }
        // Only user actions replace the error; background checks never clear what the user saw.
        if self.fw.kind != FwCheck::Background {
            self.fw.error = error;
        }
        self.fw.status = status;
    }

    pub(crate) fn firewall_card(&mut self, ui: &mut egui::Ui, pal: &Pal) {
        // Only bother the user when the firewall actually lacks this app's rules (or while a
        // repair they started is running). Ready, unknown and non-Windows states stay silent.
        let repairing = self.fw.kind == FwCheck::Repair && self.fw.job.is_some();
        let needs_attention = matches!(self.fw.status, Status::Blocked | Status::MissingRules) || repairing;
        if !needs_attention {
            return;
        }
        ui.add_space(12.0);
        let (title, detail, color) = if repairing {
            ("Applying firewall permissions…", "Windows asks for administrator approval.", pal.muted)
        } else {
            match &self.fw.status {
                Status::Blocked => (
                    "Windows Firewall: blocking rule or policy found",
                    "A rule can block this app’s ports. Allow Thunder Share on both computers; a managed policy may need your administrator.",
                    WARN,
                ),
                Status::MissingRules => (
                    "Windows Firewall: permission needed",
                    "Incoming transfer or discovery rules are missing for the network in use. Thunderbolt links usually use the Public network profile.",
                    WARN,
                ),
                Status::Ready => ("Windows Firewall: app rules ready", "", OK),
                Status::Checking => ("Checking Windows Firewall…", "", pal.muted),
                Status::Unknown(e) => ("Windows Firewall: status unavailable", e.as_str(), WARN),
                Status::Unsupported => ("Firewall: not checked automatically", "", pal.muted),
            }
        };
        let busy = self.fw.job.is_some();
        let mut repair = false;
        let mut recheck = false;
        theme::card(ui, pal, |ui| {
            ui.label(RichText::new(title).family(semibold()).color(color));
            if !detail.is_empty() {
                ui.label(RichText::new(detail).small().color(pal.muted));
            }
            if let Some(e) = &self.fw.error {
                ui.add(egui::Label::new(RichText::new(e).small().color(BAD)).selectable(true));
            }
            ui.label(
                RichText::new(
                    "Allow removes local block rules for this app and adds its transfer/discovery rules. Windows will ask for administrator approval.",
                )
                .small()
                .color(pal.muted),
            );
            ui.horizontal_wrapped(|ui| {
                repair = ui.add_enabled(!busy, theme::primary_button("Allow through firewall")).clicked();
                recheck = ui.add_enabled(!busy, egui::Button::new("Check again")).clicked();
                if ui.button("Open firewall settings").clicked() {
                    firewall::open_settings();
                }
                if busy {
                    ui.spinner();
                }
            });
            ui.label(
                RichText::new(format!("This computer: TCP {} · UDP {} · IPv4 and IPv6", self.fw_ports.0, self.fw_ports.1))
                    .small()
                    .color(pal.muted),
            );
        });
        if repair {
            self.start_firewall(FwCheck::Repair);
        } else if recheck {
            self.start_firewall(FwCheck::User);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_are_throttled() {
        let now = Instant::now();
        assert!(check_due(None, false, false));
        assert!(!check_due(Some(now), false, false));
        assert!(!check_due(Some(now), false, true), "focus within a minute of the last check");
        assert!(check_due(Some(now), true, false), "forced after a failure");
        if let Some(old) = now.checked_sub(Duration::from_secs(90)) {
            assert!(check_due(Some(old), false, true));
            assert!(!check_due(Some(old), false, false));
        }
        if let Some(old) = now.checked_sub(Duration::from_secs(301)) {
            assert!(check_due(Some(old), false, false));
        }
    }
}
