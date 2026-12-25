//! The current folder's size in the status row (#775).
//!
//! It is not shown until asked for: a click on the item count in the status row shows it, another
//! click hides it, and the count's tooltip says so. No setting, and nothing is added to listing
//! a folder: the sum over the listing runs on the click, and the part with the subfolders is
//! worked out in the background like the preview pane's folder size (`preview/folder_total.rs`),
//! by the list's own walk (`sizes.rs`), whatever the "Calculate folder sizes" setting says.
//!
//! - The files directly in the folder come first, from the listing ("12 KB in files").
//! - With subfolders, "Calculating…" follows, then the total with everything below ("3.4 GB with
//!   subfolders"). A folder with none has no second number.
//! - Leaving the folder, or searching, hides it again, and stops the walk.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use arke_core::EntryKind;
use arke_core::format::format_size;
use gpui::Context;
use rust_i18n::t;

use super::sizes::{Total, TotalWalk};
use super::{AppEvent, Explorer};

/// The folder's size, once asked for in the status row.
#[derive(Default)]
pub(super) struct StatusTotal {
    shown: Option<Shown>,
    /// Counts the asks, so a walk's late result of an earlier one is left out.
    requests: u64,
}

/// What the row says of the folder.
struct Shown {
    /// The folder it was asked in.
    dir: PathBuf,
    shelf_id: Option<String>,
    request: u64,
    /// Size of the files directly in the folder, from its listing.
    files: u64,
    /// The folder has subfolders, so there is more than `files` to wait for.
    has_folders: bool,
    total: Total,
    /// Stops the walk when dropped.
    walk: Option<TotalWalk>,
}

impl Explorer {
    /// Whether a click on the item count shows the folder's size: in a folder that is listed.
    pub(super) fn status_total_available(&self) -> bool {
        !self.search.mode
            && !self.show_loading
            && self.failed.is_none()
            && self.model.as_ref().is_some_and(|m| m.complete)
    }

    /// Whether the status row shows the folder's size now.
    pub(super) fn status_total_shown(&self) -> bool {
        self.status_total.shown.is_some()
    }

    /// A click on the item count: shows the folder's size, or hides it when it is shown.
    pub(super) fn toggle_status_total(&mut self, cx: &mut Context<Self>) {
        if self.status_total.shown.take().is_some() {
            cx.notify();
            return;
        }
        if !self.status_total_available() {
            return;
        }
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let files: u64 = model
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .map(|e| e.size)
            .sum();
        let shelf_folders = self.shelf_id.as_ref().map(|_| {
            model
                .entries
                .iter()
                .filter(|entry| entry.kind == EntryKind::Dir)
                .map(|entry| entry.path_in(&model.path))
                .collect::<Vec<_>>()
        });
        let has_folders = shelf_folders.as_ref().map_or_else(
            || model.entries.iter().any(|e| e.kind == EntryKind::Dir),
            |folders| !folders.is_empty(),
        );
        let dir = model.path.clone();
        let shelf_id = self.shelf_id.clone();
        self.status_total.requests += 1;
        let request = self.status_total.requests;
        let (total, walk) = if has_folders && shelf_id.is_some() {
            let paths = shelf_folders.unwrap_or_default();
            let count = paths.len();
            let completed = Arc::new(AtomicUsize::new(0));
            let total_bytes = Arc::new(AtomicU64::new(files));
            let known = Arc::new(AtomicBool::new(true));
            let tx = self.events_tx.clone();
            let walk =
                TotalWalk::start_each(paths, Arc::clone(&self.services.fs), cx, move |_, bytes| {
                    if let Some(bytes) = bytes {
                        total_bytes.fetch_add(bytes, Ordering::Relaxed);
                    } else {
                        known.store(false, Ordering::Relaxed);
                    }
                    if completed.fetch_add(1, Ordering::Relaxed) + 1 == count {
                        let bytes = known
                            .load(Ordering::Relaxed)
                            .then(|| total_bytes.load(Ordering::Relaxed));
                        let _ = tx.send(AppEvent::StatusFolderTotal { request, bytes });
                    }
                });
            (Total::Calculating, Some(walk))
        } else if has_folders {
            let tx = self.events_tx.clone();
            let walk = TotalWalk::start(
                dir.clone(),
                Arc::clone(&self.services.fs),
                cx,
                move |bytes| {
                    let _ = tx.send(AppEvent::StatusFolderTotal { request, bytes });
                },
            );
            (Total::Calculating, Some(walk))
        } else {
            (Total::Known(files), None)
        };
        self.status_total.shown = Some(Shown {
            dir,
            shelf_id,
            request,
            files,
            has_folders,
            total,
            walk,
        });
        cx.notify();
    }

    /// The walk finished (`None`: the folder couldn't be read).
    pub(super) fn handle_status_total(
        &mut self,
        request: u64,
        bytes: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(shown) = self
            .status_total
            .shown
            .as_mut()
            .filter(|s| s.request == request)
        {
            shown.total = Total::found(bytes);
            shown.walk = None;
            cx.notify();
        }
    }

    /// Before each render: leaving the folder, or searching, takes the size off the row.
    pub(super) fn sync_status_total(&mut self) {
        let here = self.model.as_ref().map(|m| m.path.as_path());
        if self.status_total.shown.as_ref().is_some_and(|s| {
            self.search.mode || Some(s.dir.as_path()) != here || s.shelf_id != self.shelf_id
        }) {
            self.status_total.shown = None;
        }
    }

    /// What the row adds after the item count while the size is shown.
    pub(super) fn status_total_parts(&self) -> Vec<String> {
        let Some(shown) = self.status_total.shown.as_ref() else {
            return Vec::new();
        };
        let mut parts = vec![t!("info.size_files", size = format_size(shown.files)).into_owned()];
        if shown.has_folders {
            match shown.total {
                Total::Calculating => parts.push(t!("props.calculating").into_owned()),
                Total::Known(bytes) => {
                    parts.push(t!("info.size_total", size = format_size(bytes)).into_owned());
                }
                // Never asked here: the row walks on the click.
                Total::Unknown | Total::Ask => {}
            }
        }
        parts
    }
}
