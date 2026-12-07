//! Modal dialogs: confirmations, pairing codes and incoming offers.
//!
//! Only one modal shows at a time; the others wait their turn (confirmations first, then
//! pairing prompts, then offers). Esc always takes the safe way out: Cancel for
//! confirmations and pairing, "Later" for an offer (it stays answerable from Activity).
//! Enter never accepts files or confirms a pairing code; in confirmations the focused
//! Cancel button takes Enter.

use std::path::PathBuf;

use eframe::egui::{self, RichText};
use tshare_core::util::fmt_bytes;
use tshare_core::{TransferId, TransferInfo, TransferState};

use crate::pickers::Purpose;
use crate::theme::{self, accent, semibold, Pal, BAD, OK, WARN};
use crate::{App, Confirm, Overlay, Step, UiMsg};

/// What the user chose for an incoming offer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OfferAction {
    Accept,
    SaveTo,
    Decline,
    Later,
}

fn take_escape(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

impl App {
    /// Draw the first queued modal.
    pub(crate) fn modals(&mut self, ctx: &egui::Context, pal: &Pal) {
        // An offer already open on its own Transfer page is answered there, not in a modal.
        let on_page = |id: &TransferId| self.overlay == Overlay::None && self.step == Step::Transfer && self.active == Some(*id);
        let queued = |id: &TransferId| !self.offers_later.contains(id) && !self.offers_decided.contains(id) && !on_page(id);
        let waiting = self.offers.iter().filter(|id| queued(id)).count() + self.pairing.len() + usize::from(self.confirm.is_some());
        let more = waiting.saturating_sub(1);
        if let Some(c) = self.confirm.clone() {
            self.confirm_modal(ctx, pal, c, more);
        } else if !self.pairing.is_empty() {
            self.pairing_modal(ctx, pal, more);
        } else if let Some(id) = self.offers.iter().copied().find(queued) {
            self.offer_modal(ctx, pal, id, more);
        }
    }

    fn confirm_modal(&mut self, ctx: &egui::Context, pal: &Pal, c: Confirm, more: usize) {
        let (title, body, action) = match &c {
            Confirm::ClearHistory => (
                "Clear transfer history?".to_string(),
                "This removes the list of past transfers on this computer. Received files are not deleted.".to_string(),
                "Clear history",
            ),
            Confirm::Forget(_, name) => (
                format!("Forget {name}?"),
                format!("{name} will have to pair again before it can exchange files with this computer."),
                "Forget",
            ),
        };
        let mut yes = false;
        let mut no = take_escape(ctx);
        theme::modal(ctx, pal, egui::Id::new(("confirm", format!("{c:?}"))), |ui| {
            ui.label(RichText::new(title).size(20.0).family(semibold()).color(pal.text));
            ui.add_space(4.0);
            ui.label(RichText::new(body).color(pal.muted));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                yes = theme::danger(ui, pal, action).clicked();
                let cancel = theme::secondary(ui, pal, "Cancel");
                if ui.memory(|m| m.focused().is_none()) {
                    cancel.request_focus();
                }
                no |= cancel.clicked();
            });
            more_note(ui, pal, more);
        });
        if no {
            self.confirm = None;
        } else if yes {
            self.confirm = None;
            match c {
                Confirm::ClearHistory => {
                    self.blocking(|n| {
                        n.clear_history();
                        Some(UiMsg::History(n.history()))
                    });
                    self.toast("History cleared", OK);
                }
                Confirm::Forget(id, name) => {
                    self.blocking(move |n| {
                        n.forget_device(&id);
                        Some(UiMsg::Trusted(n.trusted_devices()))
                    });
                    self.toast(format!("{name} forgotten"), OK);
                }
            }
        }
    }

    fn pairing_modal(&mut self, ctx: &egui::Context, pal: &Pal, more: usize) {
        let esc = take_escape(ctx);
        let Some(p) = self.pairing.first_mut() else { return };
        let mut answer = None;
        theme::modal(ctx, pal, egui::Id::new(("pair", p.peer)), |ui| {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(format!("Pair with {}", p.name)).size(22.0).family(semibold()).color(pal.text));
                ui.label(RichText::new("Make sure the other computer shows the same code").color(pal.muted));
                ui.add_space(14.0);
                ui.label(RichText::new(&p.code).size(46.0).monospace().family(semibold()).color(accent()));
                ui.add_space(14.0);
                if p.answered {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.label(RichText::new("Waiting for the other computer…").color(pal.muted));
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.add_space(30.0);
                        if theme::primary(ui, "Codes match").clicked() {
                            answer = Some(true);
                        }
                        if theme::secondary(ui, pal, "Cancel").clicked() || esc {
                            answer = Some(false);
                        }
                    });
                }
                more_note(ui, pal, more);
            });
        });
        let Some(ok) = answer else { return };
        p.answered = true;
        let peer = p.peer;
        if !ok {
            self.pairing.retain(|p| p.peer != peer);
        }
        self.act("Pairing", move |n| async move {
            n.confirm_pairing(peer, ok).await;
            Ok(String::new())
        });
    }

    fn offer_modal(&mut self, ctx: &egui::Context, pal: &Pal, id: TransferId, more: usize) {
        let Some(t) = self.transfers.iter().find(|t| t.id == id).cloned() else { return };
        let mut action = take_escape(ctx).then_some(OfferAction::Later);
        theme::modal(ctx, pal, egui::Id::new(("offer", id)), |ui| {
            if let Some(a) = self.offer_body(ui, pal, &t, true) {
                action = Some(a);
            }
            more_note(ui, pal, more);
        });
        if let Some(a) = action {
            self.offer_action(&t, a);
        }
    }

    /// Offer details and Accept / Save to… / Decline (and Later in the modal).
    /// Shared by the offer modal and the Transfer page.
    pub(crate) fn offer_body(&self, ui: &mut egui::Ui, pal: &Pal, t: &TransferInfo, modal: bool) -> Option<OfferAction> {
        let mut action = None;
        // The node saves into the *saved* download folder, not unsaved edits on the Settings page.
        let saved_dir = &self.saved.download_dir;
        let unsaved_dir = self.settings_edit.download_dir != *saved_dir;
        let fits = match &self.free_space {
            Some((d, Some(free), _)) if d == saved_dir => *free >= t.total_bytes,
            _ => true, // unknown free space never blocks
        };
        ui.horizontal(|ui| {
            theme::avatar(ui, &t.peer_name, accent());
            ui.vertical(|ui| {
                ui.label(RichText::new(format!("{} wants to send you", t.peer_name)).size(18.0).family(semibold()).color(pal.text));
                ui.label(RichText::new(format!("{} file(s)  ·  {}", t.total_files, fmt_bytes(t.total_bytes))).color(pal.muted));
            });
        });
        ui.add_space(10.0);
        for n in t.preview.iter().take(6) {
            ui.label(RichText::new(format!("•  {n}")).color(pal.text));
        }
        if t.preview.len() > 6 {
            ui.label(RichText::new(format!("…and {} more", t.preview.len() - 6)).color(pal.muted));
        }
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Saving to {}", saved_dir.display())).small().color(pal.muted));
        if unsaved_dir {
            ui.label(
                RichText::new("The folder changed in Settings is not saved yet. Save it there, or use “Save to…”.").small().color(WARN),
            );
        }
        if !fits {
            ui.label(
                RichText::new("Not enough free space on this drive. Use “Save to…” to choose a folder on another drive.")
                    .small()
                    .color(BAD),
            );
        }
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(fits, theme::primary_button("Accept")).clicked() {
                action = Some(OfferAction::Accept);
            }
            if ui.add_enabled_ui(!self.picker_open, |ui| theme::secondary(ui, pal, "Save to…")).inner.clicked() {
                action = Some(OfferAction::SaveTo);
            }
            if theme::danger(ui, pal, "Decline").clicked() {
                action = Some(OfferAction::Decline);
            }
            if modal && ui.add(egui::Button::new(RichText::new("Later").color(pal.muted)).frame(false)).on_hover_text("Esc").clicked() {
                action = Some(OfferAction::Later);
            }
        });
        action
    }

    pub(crate) fn offer_action(&mut self, t: &TransferInfo, a: OfferAction) {
        if t.state != TransferState::AwaitingApproval {
            return;
        }
        match a {
            OfferAction::Accept => self.answer_offer(t.id, Some(None)),
            OfferAction::SaveTo => self.request_pick(Purpose::OfferDest(t.id, t.total_bytes)),
            OfferAction::Decline => self.answer_offer(t.id, None),
            OfferAction::Later => {
                self.offers_later.insert(t.id);
                self.toast(format!("The offer from {} is waiting in Activity (⬆⬇).", t.peer_name), WARN);
            }
        }
    }

    /// `Some(dest)` accepts (into `dest` or the saved folder), `None` declines.
    pub(crate) fn answer_offer(&mut self, id: TransferId, decision: Option<Option<PathBuf>>) {
        let Some(t) = self.transfers.iter().find(|t| t.id == id && t.state == TransferState::AwaitingApproval).cloned() else {
            self.toast("This offer is no longer waiting for an answer.", WARN);
            return;
        };
        self.offers_decided.insert(id);
        match decision {
            Some(dest) => {
                self.taken_over.insert(id);
                let showing = self.overlay == Overlay::None && self.step == Step::Transfer && self.active == Some(id);
                let busy_elsewhere = self.overlay != Overlay::None
                    || !self.selection.is_empty()
                    || self.sending.is_some()
                    || (self.step == Step::Transfer && self.active != Some(id));
                if showing {
                    // Accepted on its own Transfer page: progress appears right here.
                } else if busy_elsewhere {
                    self.toast(format!("Receiving files from {}. Follow the progress in Activity (⬆⬇).", t.peer_name), OK);
                } else {
                    self.active = Some(id);
                    self.step = Step::Transfer;
                }
                self.act(
                    "Accept",
                    move |n| async move { n.accept_incoming(id, dest).await.map(|_| String::new()).map_err(|e| e.to_string()) },
                );
            }
            None => {
                if self.step == Step::Transfer && self.active == Some(id) {
                    self.leave_transfer_page();
                }
                self.act("Decline", move |n| async move {
                    n.reject_incoming(id).await;
                    Ok(String::new())
                });
            }
        }
    }
}

fn more_note(ui: &mut egui::Ui, pal: &Pal, more: usize) {
    if more > 0 {
        ui.add_space(8.0);
        ui.label(RichText::new(format!("{more} more waiting after this")).small().color(pal.muted));
    }
}
