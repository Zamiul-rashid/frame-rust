//! [`UiApp`] side of the Browse Folder picker: the folder dialog, the scan thread, the
//! `window.__framePicker` messages to `picker.js`, and adding the ticked items.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::UiApp;
use crate::browse::{self, FileRole, FoundItem, PickerAction, ScanLimits, ScanReport};
use crate::i18n::tr_or;
use crate::ipc::{UiRequest, UiToast};
use crate::protocol::UI_ORIGIN;
use crate::window::pick_folder_dialog;

/// Shortest time between two progress messages to the page.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);

enum ScanMessage {
    Progress(usize),
    Done {
        report: ScanReport,
        known: Vec<bool>,
    },
}

struct RunningScan {
    messages: Receiver<ScanMessage>,
    cancel: Arc<AtomicBool>,
    /// The folder shown in the picker's header; empty for a multi-item drop.
    folder: String,
}

impl Drop for RunningScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Picker state held by [`UiApp`].
#[derive(Default)]
pub(super) struct PickerState {
    scan: Option<RunningScan>,
    open: bool,
}

impl PickerState {
    pub(super) const fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }
}

/// The request for files dropped onto the window: the picker for a folder or several
/// files, the direct import for one file.
pub(super) fn drop_request(paths: Vec<String>) -> UiRequest {
    if browse::opens_picker(&paths) {
        UiRequest::PickerDrop { paths }
    } else {
        UiRequest::ImportDroppedPaths { paths }
    }
}

impl UiApp {
    fn push_picker(&self, message: &Value) {
        if let Some(session) = &self.session {
            let script = format!("window.__framePicker && window.__framePicker({message});");
            let _ = session.webview.evaluate_script(&script);
        }
    }

    fn close_picker(&mut self) {
        self.picker = PickerState::default();
        self.previews.browse.close();
    }

    pub(super) fn handle_picker(&mut self, action: PickerAction) {
        match action {
            PickerAction::Choose => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                let title = tr_or(&language, "picker.dialogTitle", "Choose a folder to browse");
                if let Some(folder) = pick_folder_dialog(owner, title) {
                    let shown = folder.display().to_string();
                    self.start_scan(vec![folder], shown);
                }
            }
            PickerAction::Close => {
                self.close_picker();
                self.push_picker(&json!({ "state": "closed" }));
            }
            PickerAction::Add { session, ids } => self.add_picked(session, &ids),
        }
    }

    /// Opens the picker on dropped files and folders; archives are unpacked as before.
    pub(super) fn open_dropped(&mut self, paths: Vec<String>) {
        let (archives, others): (Vec<String>, Vec<String>) = paths
            .into_iter()
            .partition(|p| browse::is_archive(Path::new(p)));
        if !archives.is_empty() {
            self.handle_ipc(UiRequest::ImportDroppedPaths { paths: archives });
        }
        if others.is_empty() {
            return;
        }
        let shown = match others.as_slice() {
            [one] => one.clone(),
            _ => String::new(),
        };
        self.start_scan(others.into_iter().map(PathBuf::from).collect(), shown);
    }

    fn start_scan(&mut self, inputs: Vec<PathBuf>, folder: String) {
        self.close_picker();
        // Imported paths too: a file that came back since the last rescan is not new.
        let imported = self.settings.imported_wallpapers.iter();
        let library: Vec<String> = self
            .library
            .iter()
            .map(|w| w.path.clone())
            .chain(imported.map(|p| p.to_string_lossy().into_owned()))
            .collect();
        let (sender, messages) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let mut sent = Instant::now();
            let report = browse::scan(&inputs, ScanLimits::default(), &cancelled, |found| {
                if sent.elapsed() >= PROGRESS_EVERY {
                    sent = Instant::now();
                    let _ = sender.send(ScanMessage::Progress(found));
                }
            });
            if let Some(report) = report {
                let keys = browse::library_keys(library.iter().map(String::as_str));
                let known = report
                    .items
                    .iter()
                    .map(|item| browse::in_library(&keys, &item.path))
                    .collect();
                let _ = sender.send(ScanMessage::Done { report, known });
            }
        });
        self.picker = PickerState {
            scan: Some(RunningScan {
                messages,
                cancel,
                folder,
            }),
            open: true,
        };
        self.push_picker(&json!({ "state": "scanning", "found": 0 }));
    }

    /// Forwards scan progress and results, and drops the session once the window is gone.
    pub(super) fn poll_picker(&mut self) {
        if self.session.is_none() {
            if self.picker.open {
                self.close_picker();
            }
            return;
        }
        while let Some(scan) = &self.picker.scan {
            match scan.messages.try_recv() {
                Ok(ScanMessage::Progress(found)) => {
                    self.push_picker(&json!({ "state": "scanning", "found": found }));
                }
                Ok(ScanMessage::Done { report, known }) => {
                    let folder = scan.folder.clone();
                    self.picker.scan = None;
                    self.show_results(report, &known, &folder);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    tracing::warn!("the folder scan stopped without a result");
                    self.close_picker();
                    self.push_picker(&json!({ "state": "closed" }));
                }
            }
        }
    }

    fn show_results(&mut self, report: ScanReport, known: &[bool], folder: &str) {
        let limits = ScanLimits::default();
        let item_limit = report.item_limit_hit.then_some(limits.max_items);
        let depth_limit = report.depth_limit_hit.then_some(limits.max_depth);
        let folder_limit = report.dir_limit_hit.then_some(limits.max_dirs);
        let session = self.previews.browse.open(report.items.clone());
        let items: Vec<Value> = report
            .items
            .iter()
            .zip(known)
            .enumerate()
            .map(|(id, (item, &in_library))| self.item_json(session, id, item, in_library))
            .collect();
        self.push_picker(&json!({
            "state": "ready",
            "session": session,
            "folder": folder,
            "items": items,
            "itemLimit": item_limit,
            "depthLimit": depth_limit,
            "folderLimit": folder_limit,
            "unreadable": report.unreadable,
            "skippedLinks": report.skipped_links,
            "skippedNames": report.skipped_names,
        }));
    }

    fn item_json(&self, session: u64, id: usize, item: &FoundItem, in_library: bool) -> Value {
        let url = |kind: &str| format!("{UI_ORIGIN}/browse/{session}/{id}/{kind}");
        let preview = self.previews.browse.resolve(session, id, FileRole::Preview);
        let media = self.previews.browse.resolve(session, id, FileRole::Media);
        let still = preview
            .as_ref()
            .filter(|p| !crate::protocol::is_video_preview_path(p));
        let too_large = media
            .as_ref()
            .and_then(|p| p.metadata().ok())
            .is_some_and(|m| browse::media_too_large(m.len()));
        json!({
            "id": id,
            "title": item.title,
            "folder": item.folder,
            "kind": item.kind,
            "thumb": preview.as_ref().map(|_| url("thumb")),
            "full": still.map(|_| url("full")),
            "media": media.as_ref().filter(|_| !too_large).map(|_| url("media")),
            "tooLarge": too_large,
            // A project's still says nothing about the wallpaper's own size.
            "ownPicture": still.is_some_and(|_| item.path.is_file()),
            "inLibrary": in_library,
        })
    }

    fn add_picked(&mut self, session: u64, ids: &[usize]) {
        let paths = self.previews.browse.paths(session, ids);
        if paths.is_empty() {
            return;
        }
        match browse::add_to_library(&mut self.settings, &paths, &self.config_path) {
            Ok(added) => {
                self.close_picker();
                self.push_picker(&json!({ "state": "closed", "added": true }));
                self.rescan_library();
                let message = if added == 1 {
                    self.tr_ui(
                        "toast.addedToLibraryOne",
                        "Added 1 wallpaper to your library",
                    )
                } else {
                    let count = added.to_string();
                    self.tr_ui_fmt(
                        "toast.addedToLibrary",
                        "Added {count} wallpapers to your library",
                        &[("count", count.as_str())],
                    )
                };
                self.push_state_to_ui(Some(UiToast {
                    kind: "ok".into(),
                    message,
                }));
            }
            Err(error) => {
                let message = self.tr_ui_fmt(
                    "toast.addFailed",
                    "Could not save the library: {error}",
                    &[("error", error.as_str())],
                );
                self.push_picker(&json!({ "state": "error", "message": message }));
            }
        }
    }
}
