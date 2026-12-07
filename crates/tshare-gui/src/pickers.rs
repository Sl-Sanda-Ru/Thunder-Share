//! Native file and folder dialogs, run on the Tokio runtime so the UI keeps drawing.
//! Dialogs are parented to the main window where the platform supports it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tshare_core::TransferId;

use crate::theme::{BAD, WARN};
use crate::{App, UiMsg};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    SendFiles,
    SendFolders,
    DownloadDir,
    /// "Save to…" for an incoming offer of `need` bytes.
    OfferDest(TransferId, u64),
}

pub struct Picked {
    pub purpose: Purpose,
    pub paths: Option<Vec<PathBuf>>,
    /// The dialog returned almost at once, which usually means it could not open.
    pub quick: bool,
    /// Free-space check of the chosen folder, for [`Purpose::OfferDest`].
    pub space: Option<Result<(), String>>,
}

impl App {
    /// Ask for a dialog; it opens at the end of this frame, when the window handle is available.
    pub(crate) fn request_pick(&mut self, purpose: Purpose) {
        if !self.picker_open && self.pick_request.is_none() {
            self.pick_request = Some(purpose);
        }
    }

    pub(crate) fn launch_picker(&mut self, frame: &eframe::Frame) {
        let Some(purpose) = self.pick_request.take() else { return };
        let d = rfd::AsyncFileDialog::new().set_parent(frame);
        let d = match purpose {
            Purpose::SendFiles => d.set_title("Choose files to send"),
            Purpose::SendFolders => d.set_title("Choose folders to send"),
            Purpose::DownloadDir => d.set_title("Save received files to").set_directory(&self.settings_edit.download_dir),
            Purpose::OfferDest(..) => d.set_title("Save these files to").set_directory(&self.saved.download_dir),
        };
        self.picker_open = true;
        let send = self.sender();
        self.rt.spawn(async move {
            let t0 = Instant::now();
            let all = |v: Vec<rfd::FileHandle>| v.into_iter().map(|h| h.path().to_path_buf()).collect::<Vec<_>>();
            let paths = match purpose {
                Purpose::SendFiles => d.pick_files().await.map(all),
                Purpose::SendFolders => d.pick_folders().await.map(all),
                Purpose::DownloadDir | Purpose::OfferDest(..) => d.pick_folder().await.map(|h| vec![h.path().to_path_buf()]),
            };
            let quick = t0.elapsed() < Duration::from_millis(400);
            let space = match (purpose, paths.as_ref().and_then(|p| p.first())) {
                (Purpose::OfferDest(_, need), Some(dir)) => {
                    let dir = dir.clone();
                    Some(tokio::task::spawn_blocking(move || tshare_core::node::check_free_space(&dir, need)).await.unwrap_or(Ok(())))
                }
                _ => None,
            };
            send(UiMsg::Picked(Picked { purpose, paths, quick, space }));
        });
    }

    pub(crate) fn picked(&mut self, p: Picked) {
        self.picker_open = false;
        let Some(paths) = p.paths.filter(|v| !v.is_empty()) else {
            if p.quick && cfg!(target_os = "linux") {
                self.toast(
                    "Could not open the file chooser. Install xdg-desktop-portal with a backend (-gtk, -kde or -gnome) or zenity, \
                     or drag files onto this window.",
                    WARN,
                );
            }
            return;
        };
        match p.purpose {
            Purpose::SendFiles | Purpose::SendFolders => self.add_files(paths),
            Purpose::DownloadDir => {
                // Like every other setting, the folder takes effect with "Save changes".
                self.settings_edit.download_dir = paths[0].clone();
            }
            Purpose::OfferDest(id, _) => match p.space.unwrap_or(Ok(())) {
                Ok(()) => self.answer_offer(id, Some(Some(paths[0].clone()))),
                Err(e) => self.toast(e, BAD),
            },
        }
    }
}
