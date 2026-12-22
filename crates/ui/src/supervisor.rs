//! Live background wallpaper worker supervisor backed by a Win32 RAII Job Object.
//!
//! Supports both single all-displays playback (`"default"`) and **independent per-monitor**
//! workers (`\\.\DISPLAY1`, `\\.\DISPLAY2`, ...) so multi-monitor users can run different
//! Scene, Video, Web, or Application wallpapers on each display simultaneously with 100%
//! crash isolation and zero leaked processes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
#[cfg(windows)]
use std::mem::size_of;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use frame_scene::{AppSettings, StreamTelemetry};
use serde::Serialize;

use crate::i18n::{tr_fmt, tr_or};
#[cfg(target_os = "linux")]
use crate::linux::worker::{
    OwnedJobObject, OwnedNamedEvent, die_with_parent, terminate_child, tree_memory_mb,
    wait_for_stopping_workers,
};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
#[cfg(windows)]
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
#[cfg(windows)]
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
#[cfg(windows)]
use windows::core::PCWSTR;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RETIRING_WORKER_MAX_WAIT: Duration = Duration::from_secs(12);

/// Serializable playback status pushed to the desktop UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisorStatus {
    /// `"running"`, `"paused"`, `"stopped"`, or `"error"`.
    pub state: String,
    /// Primary active wallpaper path (or first running monitor's wallpaper).
    pub active_path: Option<String>,
    /// Wallpapers that have a live worker now; an assigned one whose worker failed is not here.
    pub playing_paths: Vec<String>,
    /// Human-readable title of the active wallpaper(s).
    pub active_title: Option<String>,
    /// Number of active independent wallpaper workers.
    pub worker_count: usize,
    /// Primary active worker PID when running.
    pub pid: Option<u32>,
    /// Total live Working Set RAM across all running wallpaper workers in MiB.
    pub memory_mb: Option<f32>,
    /// Live network & playback telemetry from the active stream worker (if streaming).
    pub stream_telemetry: Option<StreamTelemetry>,
    /// Total stream bytes downloaded across the entire `frame-rust` app session.
    pub session_network_bytes: u64,
    /// Whether playback is manually paused.
    pub paused: bool,
    /// Whether global audio is muted.
    pub muted: bool,
    /// Most recent launch or exit diagnostic, if any.
    pub last_error: Option<String>,
}

type SharedTelemetry = Arc<Mutex<Option<StreamTelemetry>>>;

struct WorkerSlot {
    monitor_key: String,
    wallpaper_path: PathBuf,
    title: String,
    child: Option<Child>,
    telemetry: SharedTelemetry,
    /// Muted because another worker already plays this wallpaper's sound.
    quiet: bool,
}

/// RAII Win32 manual-reset named event used to detect when a newly spawned wallpaper worker
/// has painted its first frame so the previous worker can be retired with zero blank gap.
#[cfg(windows)]
struct OwnedNamedEvent(HANDLE);

#[cfg(windows)]
impl OwnedNamedEvent {
    fn create(name: &str) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string valid for the `CreateEventW` call.
        let handle =
            unsafe { CreateEventW(None, true, false, PCWSTR::from_raw(wide.as_ptr())) }.ok()?;
        Some(Self(handle))
    }

    fn is_signaled(&self) -> bool {
        // SAFETY: `self.0` is a live kernel event handle owned until `Drop`.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

#[cfg(windows)]
impl Drop for OwnedNamedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases the event handle owned by this RAII guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// What a displaced worker was showing, to restore it if its replacement fails.
#[cfg(target_os = "linux")]
struct Displaced {
    slot_key: String,
    wallpaper_path: PathBuf,
    title: String,
    telemetry: SharedTelemetry,
    quiet: bool,
}

struct RetiringWorker {
    child: Child,
    monitor_key: String,
    ready_event: Option<OwnedNamedEvent>,
    /// For an all-displays worker split into per-monitor ones: the slots that take over its
    /// monitors, each with its own ready event. All of them have to paint before it stops.
    heirs: Vec<(String, Option<OwnedNamedEvent>)>,
    started_at: Instant,
}

/// RAII Win32 Job Object ensuring all spawned child processes terminate on drop.
#[cfg(windows)]
pub(crate) struct OwnedJobObject(HANDLE);

#[cfg(windows)]
impl OwnedJobObject {
    pub(crate) fn new_kill_on_close() -> Result<Self, String> {
        // SAFETY: `CreateJobObjectW(None, None)` creates an anonymous Job Object handle.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` matches `JobObjectExtendedLimitInformation` and `handle` is valid.
        let res = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if let Err(e) = res {
            // SAFETY: Roll back handle on setup error.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(format!("SetInformationJobObject failed: {e}"));
        }
        Ok(Self(handle))
    }

    pub(crate) fn assign(&self, child: &Child) {
        let proc_handle = HANDLE(child.as_raw_handle());
        // SAFETY: Both handles are valid live Win32 kernel handles.
        unsafe {
            let _ = AssignProcessToJobObject(self.0, proc_handle);
        }
    }
}

#[cfg(windows)]
impl Drop for OwnedJobObject {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Closing the Job Object triggers `KILL_ON_JOB_CLOSE` for all live workers.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Manages one or more isolated background wallpaper worker processes (all-displays or per-monitor).
pub struct WallpaperSupervisor {
    worker_exe: PathBuf,
    job: Option<OwnedJobObject>,
    workers: BTreeMap<String, WorkerSlot>,
    retiring: Vec<RetiringWorker>,
    completed_network_bytes: u64,
    next_event_seq: u64,
    paused: bool,
    last_error: Option<String>,
    /// [`Self::stop`] was the last word, so a monitor change must not start anything.
    #[cfg(target_os = "linux")]
    halted: bool,
    /// Displaced workers by PID.
    #[cfg(target_os = "linux")]
    displaced: BTreeMap<u32, Displaced>,
}

impl WallpaperSupervisor {
    /// Creates a new supervisor resolving the sibling `frame-tools.exe` worker binary.
    #[must_use]
    pub fn new() -> Self {
        let worker_exe = resolve_worker_executable();
        let job = OwnedJobObject::new_kill_on_close().ok();
        Self {
            worker_exe,
            job,
            workers: BTreeMap::new(),
            retiring: Vec::new(),
            completed_network_bytes: 0,
            next_event_seq: 1,
            paused: false,
            last_error: None,
            #[cfg(target_os = "linux")]
            halted: false,
            #[cfg(target_os = "linux")]
            displaced: BTreeMap::new(),
        }
    }

    /// Returns the resolved path of the background worker executable.
    #[must_use]
    pub fn worker_executable(&self) -> &Path {
        &self.worker_exe
    }

    /// Launches (or replaces) the wallpaper on `monitor_key` (`"default"` for all monitors, or a
    /// specific Windows display device name like `\\.\DISPLAY1`). The other monitors keep
    /// showing what they showed.
    pub fn apply_on_monitor(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        let connected = connected_monitors();
        self.apply_with_monitors(monitor_key, wallpaper_path, title, settings, &connected)
    }

    fn apply_with_monitors(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
        connected: &BTreeSet<String>,
    ) -> Result<(), String> {
        let key = if monitor_key.trim().is_empty() {
            "default".to_string()
        } else {
            monitor_key.trim().to_string()
        };
        #[cfg(target_os = "linux")]
        let key = {
            self.halted = false;
            if key == "default" {
                key
            } else if let Some(target) = crate::linux::monitors::plan_target(
                &key,
                settings.resolved_default_monitor(),
                settings.monitors.keys(),
                connected,
            ) {
                target
            } else {
                tracing::info!(monitor = %key, "monitor not connected; its wallpaper stays saved");
                return Ok(());
            }
        };

        // One display given what all displays already show needs no worker of its own.
        let key = match self.workers.get("default") {
            Some(all) if all.wallpaper_path == wallpaper_path => "default".to_string(),
            _ => key,
        };

        let resolved_title = title.unwrap_or_else(|| {
            wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_else(|| tr_or(&settings.language, "common.wallpaper", "Wallpaper"))
                .to_string()
        });

        self.paused = false;
        self.last_error = None;

        #[cfg(target_os = "linux")]
        self.remember_displaced(&key);

        // Collect previously active children so they stay visible on the desktop while the
        // new worker initializes, then retire cleanly the instant frame 1 signals readiness.
        let mut old_children: Vec<Child> = Vec::new();
        let mut split: Option<WorkerSlot> = None;
        let mut flushed_bytes: u64 = 0;
        if key == "default" {
            for (_, mut slot) in std::mem::take(&mut self.workers) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&slot.telemetry));
                if let Some(c) = slot.child.take() {
                    old_children.push(c);
                }
            }
        } else {
            split = self.workers.remove("default");
            if let Some(old_default) = &split {
                flushed_bytes =
                    flushed_bytes.saturating_add(take_slot_bytes(&old_default.telemetry));
            }
            if let Some(mut old_slot) = self.workers.remove(&key) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&old_slot.telemetry));
                if let Some(c) = old_slot.child.take() {
                    old_children.push(c);
                }
            }
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed_bytes);

        // Only attach an overlap ready-event when there is at least one previous worker to retire.
        let (event_name, mut ready_event) = if old_children.is_empty() && split.is_none() {
            (None, None)
        } else {
            self.new_ready_event()
        };

        let slot = match self.start_slot(
            &key,
            wallpaper_path,
            resolved_title,
            settings,
            event_name.as_deref(),
        ) {
            Ok(slot) => slot,
            Err(err) => {
                // New spawn failed immediately: tear down displaced workers cleanly, but leave
                // an all-displays worker covering the other monitors.
                for c in old_children {
                    terminate_child(c);
                }
                if let Some(all) = split {
                    self.workers.insert("default".to_string(), all);
                }
                return Err(err);
            }
        };

        // Keep at most the latest displaced worker(s) overlapping on this display; kill any older
        // stale retiring ones, but leave other displays' hand-offs running.
        self.terminate_retiring_children(&key);
        if !old_children.is_empty() {
            let now = Instant::now();
            for c in old_children {
                self.retiring.push(RetiringWorker {
                    child: c,
                    monitor_key: key.clone(),
                    ready_event: if split.is_none() {
                        ready_event.take()
                    } else {
                        None
                    },
                    heirs: Vec::new(),
                    started_at: now,
                });
            }
        }

        self.workers.insert(key.clone(), slot);
        if let Some(mut all) = split {
            let mut heirs = vec![(key.clone(), ready_event)];
            for monitor in connected {
                if self.workers.contains_key(monitor) {
                    continue;
                }
                let (event_name, ready_event) = self.new_ready_event();
                let path = all.wallpaper_path.clone();
                match self.start_slot(
                    monitor,
                    path,
                    all.title.clone(),
                    settings,
                    event_name.as_deref(),
                ) {
                    Ok(slot) => {
                        self.workers.insert(monitor.clone(), slot);
                        heirs.push((monitor.clone(), ready_event));
                    }
                    Err(err) => tracing::warn!("could not keep the wallpaper on {monitor}: {err}"),
                }
            }
            if let Some(child) = all.child.take() {
                self.retiring.push(RetiringWorker {
                    child,
                    monitor_key: "default".to_string(),
                    ready_event: None,
                    heirs,
                    started_at: Instant::now(),
                });
            }
        }
        self.restore_audio(settings);
        Ok(())
    }

    /// Restarts one muted duplicate with sound if the worker that played its wallpaper is gone.
    pub fn restore_audio(&mut self, settings: &AppSettings) {
        if self.paused {
            return;
        }
        let orphan = self.workers.iter().find(|(_, slot)| {
            slot.quiet && slot.child.is_some() && !self.has_sound(&slot.wallpaper_path, "")
        });
        let Some((key, slot)) = orphan else {
            return;
        };
        let (key, path, title) = (key.clone(), slot.wallpaper_path.clone(), slot.title.clone());
        let connected = connected_monitors();
        let connected = if connected.is_empty() {
            self.workers.keys().cloned().collect()
        } else {
            connected
        };
        if let Err(err) = self.apply_with_monitors(&key, path, Some(title), settings, &connected) {
            tracing::warn!("could not restore the sound on {key}: {err}");
        }
    }

    /// `true` if a worker other than `except` plays the sound of `wallpaper_path`.
    fn has_sound(&self, wallpaper_path: &Path, except: &str) -> bool {
        self.workers.iter().any(|(key, slot)| {
            key != except
                && !slot.quiet
                && slot.child.is_some()
                && slot.wallpaper_path == wallpaper_path
        })
    }

    fn new_ready_event(&mut self) -> (Option<String>, Option<OwnedNamedEvent>) {
        let seq = self.next_event_seq;
        self.next_event_seq = self.next_event_seq.wrapping_add(1);
        let name = format!("Local\\frame-rust-ready-{}-{seq}", std::process::id());
        let ev = OwnedNamedEvent::create(&name);
        (ev.as_ref().map(|_| name), ev)
    }

    /// Spawns the worker of one slot, muted if its wallpaper is already heard elsewhere.
    fn start_slot(
        &mut self,
        key: &str,
        wallpaper_path: PathBuf,
        title: String,
        settings: &AppSettings,
        ready_event_name: Option<&str>,
    ) -> Result<WorkerSlot, String> {
        let quiet = self.has_sound(&wallpaper_path, key);
        let (child, telemetry) =
            self.spawn_worker_process(key, &wallpaper_path, settings, ready_event_name, quiet)?;
        Ok(WorkerSlot {
            monitor_key: key.to_string(),
            wallpaper_path,
            title,
            child: Some(child),
            telemetry,
            quiet,
        })
    }

    /// Launches a wallpaper across all displays (`"default"`).
    pub fn apply(
        &mut self,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        self.apply_on_monitor("default", wallpaper_path, title, settings)
    }

    /// Stops all active wallpaper workers and clears assignments.
    pub fn stop(&mut self) {
        self.terminate_all_children();
        self.workers.clear();
        self.paused = false;
        self.last_error = None;
        #[cfg(target_os = "linux")]
        {
            self.halted = true;
        }
    }

    /// The keys of the current worker slots; `None` after [`Self::stop`].
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn worker_keys(&self) -> Option<Vec<String>> {
        (!self.halted).then(|| self.workers.keys().cloned().collect())
    }

    /// Pauses or resumes all active wallpapers (stopping workers while paused for guaranteed 0% GPU).
    pub fn set_paused(&mut self, paused: bool, settings: &AppSettings) -> Result<(), String> {
        if self.paused == paused {
            return Ok(());
        }
        self.paused = paused;
        if paused {
            self.terminate_all_children();
            Ok(())
        } else {
            self.last_error = None;
            let keys: Vec<String> = self.workers.keys().cloned().collect();
            for key in keys {
                let path = self.workers[&key].wallpaper_path.clone();
                let quiet = self.has_sound(&path, &key);
                let (child, telemetry) =
                    self.spawn_worker_process(&key, &path, settings, None, quiet)?;
                if let Some(slot) = self.workers.get_mut(&key) {
                    slot.child = Some(child);
                    slot.telemetry = telemetry;
                    slot.quiet = quiet;
                }
            }
            Ok(())
        }
    }

    /// Stops a single per-monitor worker if active (used when rescoping the default display).
    pub fn stop_monitor(&mut self, monitor_key: &str) {
        self.terminate_retiring_children(monitor_key);
        if let Some(mut slot) = self.workers.remove(monitor_key) {
            self.completed_network_bytes = self
                .completed_network_bytes
                .saturating_add(take_slot_bytes(&slot.telemetry));
            if let Some(child) = slot.child.take() {
                terminate_child(child);
            }
        }
    }

    /// Restarts all active wallpaper workers using zero-gap overlap hotswap so updated
    /// properties or settings take effect with zero desktop flash.
    pub fn reload(&mut self, settings: &AppSettings) -> Result<(), String> {
        if self.workers.is_empty() || self.paused {
            return Ok(());
        }
        let targets: Vec<(String, PathBuf, String)> = self
            .workers
            .iter()
            .map(|(k, s)| (k.clone(), s.wallpaper_path.clone(), s.title.clone()))
            .collect();
        self.last_error = None;
        for (key, path, title) in targets {
            self.apply_on_monitor(&key, path, Some(title), settings)?;
        }
        Ok(())
    }

    /// Returns the primary active wallpaper path, if any.
    #[must_use]
    pub fn active_path(&self) -> Option<&Path> {
        self.workers
            .get("default")
            .or_else(|| self.workers.values().next())
            .map(|s| s.wallpaper_path.as_path())
    }

    /// Returns `true` if `path` is currently assigned to any running or paused worker.
    #[must_use]
    pub fn has_active_path(&self, normalized_key: &str) -> bool {
        self.workers
            .values()
            .any(|s| frame_scene::normalize_wallpaper_key(&s.wallpaper_path) == normalized_key)
    }

    /// Returns whether manual pause is enabled.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The failure the status currently reports.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Rewords or clears the reported failure.
    #[cfg(target_os = "linux")]
    pub(crate) fn set_last_error(&mut self, message: Option<String>) {
        self.last_error = message;
    }

    /// Returns `true` while an active worker has reported live streaming telemetry.
    #[must_use]
    pub fn has_stream_telemetry(&self) -> bool {
        self.workers
            .values()
            .any(|s| s.child.is_some() && s.telemetry.lock().ok().is_some_and(|g| g.is_some()))
    }

    /// Returns `true` while an overlap-hotswap transition still has a previous worker waiting to retire.
    #[must_use]
    pub fn has_retiring(&self) -> bool {
        !self.retiring.is_empty()
    }

    /// Polls liveness of all active worker children and retires overlap-hotswap workers once the
    /// replacement signals readiness; returns `true` if any active worker exited.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for slot in self.workers.values_mut() {
            let Some(child) = slot.child.as_mut() else {
                continue;
            };
            match child.try_wait() {
                Ok(Some(exit)) => {
                    slot.child = None;
                    self.completed_network_bytes = self
                        .completed_network_bytes
                        .saturating_add(take_slot_bytes(&slot.telemetry));
                    if !exit.success() {
                        let detail = read_last_worker_error_line();
                        let msg = detail.unwrap_or_else(|| {
                            format!("Worker ({}) exited with status {exit}", slot.monitor_key)
                        });
                        tracing::error!(
                            monitor = %slot.monitor_key,
                            wallpaper = %slot.wallpaper_path.display(),
                            "wallpaper worker failed: {msg}"
                        );
                        self.last_error = Some(msg);
                    }
                    changed = true;
                }
                Ok(None) => {}
                Err(e) => {
                    slot.child = None;
                    self.last_error = Some(format!("Failed to poll worker process: {e}"));
                    changed = true;
                }
            }
        }
        #[cfg(target_os = "linux")]
        self.restore_displaced();
        self.poll_retiring();
        changed
    }

    /// Records the workers that applying to `key` is about to displace.
    #[cfg(target_os = "linux")]
    fn remember_displaced(&mut self, key: &str) {
        let retiring: BTreeSet<u32> = self.retiring.iter().map(|r| r.child.id()).collect();
        self.displaced.retain(|pid, _| retiring.contains(pid));
        for (slot_key, slot) in &self.workers {
            if (key == "default" || slot_key == "default" || slot_key == key)
                && let Some(child) = &slot.child
            {
                self.displaced.insert(
                    child.id(),
                    Displaced {
                        slot_key: slot_key.clone(),
                        wallpaper_path: slot.wallpaper_path.clone(),
                        title: slot.title.clone(),
                        telemetry: Arc::clone(&slot.telemetry),
                        quiet: slot.quiet,
                    },
                );
            }
        }
    }

    /// Puts a split all-displays worker back when one of its replacements exited before
    /// signalling ready.
    #[cfg(target_os = "linux")]
    fn restore_split(&mut self) {
        let failed = self.retiring.iter().position(|r| {
            r.heirs.iter().any(|(key, event)| {
                event.as_ref().is_some_and(|e| !e.is_signaled())
                    && self.workers.get(key).is_some_and(|s| s.child.is_none())
            })
        });
        let Some(mut old) = failed.map(|i| self.retiring.remove(i)) else {
            return;
        };
        if !matches!(old.child.try_wait(), Ok(None)) {
            return;
        }
        let Some(d) = self.displaced.remove(&old.child.id()) else {
            terminate_child(old.child);
            return;
        };
        for (key, _) in &old.heirs {
            if let Some(mut slot) = self.workers.remove(key) {
                terminate_slot(&mut slot);
            }
        }
        self.workers.insert(
            d.slot_key.clone(),
            WorkerSlot {
                monitor_key: d.slot_key,
                wallpaper_path: d.wallpaper_path,
                title: d.title,
                child: Some(old.child),
                telemetry: d.telemetry,
                quiet: d.quiet,
            },
        );
    }

    /// Keeps the previous wallpaper when its replacement exited before signalling ready.
    #[cfg(target_os = "linux")]
    fn restore_displaced(&mut self) {
        // A slot without a child while its old worker still waits for the ready event means the
        // replacement exited; only failures leave `last_error` set.
        if self.last_error.is_none() {
            return;
        }
        self.restore_split();
        let failed: Vec<String> = self
            .retiring
            .iter()
            .filter(|r| r.ready_event.as_ref().is_some_and(|e| !e.is_signaled()))
            .filter(|r| {
                self.workers
                    .get(&r.monitor_key)
                    .is_some_and(|s| s.child.is_none())
            })
            .map(|r| r.monitor_key.clone())
            .collect();
        for key in failed {
            let old: Vec<RetiringWorker> = self
                .retiring
                .extract_if(.., |r| r.monitor_key == key)
                .collect();
            self.workers.remove(&key);
            for mut r in old {
                if matches!(r.child.try_wait(), Ok(None))
                    && let Some(d) = self.displaced.remove(&r.child.id())
                {
                    self.workers.insert(
                        d.slot_key.clone(),
                        WorkerSlot {
                            monitor_key: d.slot_key,
                            wallpaper_path: d.wallpaper_path,
                            title: d.title,
                            child: Some(r.child),
                            telemetry: d.telemetry,
                            quiet: d.quiet,
                        },
                    );
                } else {
                    terminate_child(r.child);
                }
            }
        }
    }

    /// Drops the slots of workers that exited, so a reload does not start them again.
    #[cfg(target_os = "linux")]
    pub fn forget_exited(&mut self) {
        self.workers.retain(|_, slot| slot.child.is_some());
    }

    fn poll_retiring(&mut self) {
        if self.retiring.is_empty() {
            return;
        }
        // Only one worker displaced by a replacement holds its ready event, so match by display key.
        let ready_keys: BTreeSet<String> = self
            .retiring
            .iter()
            .filter(|r| {
                r.ready_event
                    .as_ref()
                    .is_some_and(OwnedNamedEvent::is_signaled)
            })
            .map(|r| r.monitor_key.clone())
            .collect();
        let mut idx = 0;
        while idx < self.retiring.len() {
            let r = &mut self.retiring[idx];
            let gone = |key: &str| self.workers.get(key).is_none_or(|s| s.child.is_none());
            let replacement_gone = r.heirs.is_empty() && gone(&r.monitor_key);
            // Every heir has to be done: painted, or no longer running.
            let heirs_ready = !r.heirs.is_empty()
                && r.heirs.iter().all(|(key, event)| {
                    gone(key) || event.as_ref().is_some_and(OwnedNamedEvent::is_signaled)
                });
            let timed_out = r.started_at.elapsed() >= RETIRING_WORKER_MAX_WAIT;
            let already_exited = matches!(r.child.try_wait(), Ok(Some(_)) | Err(_));
            let ready = ready_keys.contains(&r.monitor_key);
            if already_exited || ready || heirs_ready || replacement_gone || timed_out {
                let retired = self.retiring.swap_remove(idx);
                if !already_exited {
                    terminate_child(retired.child);
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Queries the memory (PSS) of all running workers and their helper processes in MiB.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn worker_memory_mb(&self) -> Option<f32> {
        let pids: Vec<u32> = self
            .workers
            .values()
            .filter_map(|slot| slot.child.as_ref().map(Child::id))
            .collect();
        if pids.is_empty() {
            return None;
        }
        tree_memory_mb(&pids)
    }

    /// Queries total live Working Set memory across all running workers in MiB.
    #[cfg(windows)]
    #[must_use]
    pub fn worker_memory_mb(&self) -> Option<f32> {
        let mut total_bytes: usize = 0;
        let mut any = false;
        for slot in self.workers.values() {
            let Some(child) = slot.child.as_ref() else {
                continue;
            };
            let handle = HANDLE(child.as_raw_handle());
            let mut pmc = PROCESS_MEMORY_COUNTERS {
                cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            // SAFETY: `handle` is a live child process handle and `pmc.cb` matches the struct size.
            if unsafe {
                GetProcessMemoryInfo(
                    handle,
                    &mut pmc,
                    size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
            }
            .is_ok()
            {
                total_bytes = total_bytes.saturating_add(pmc.WorkingSetSize);
                any = true;
            }
        }
        any.then(|| (total_bytes as f32) / (1024.0 * 1024.0))
    }

    /// Builds a serializable snapshot of the supervisor state for the UI.
    #[must_use]
    pub fn status(&self, settings: &AppSettings) -> SupervisorStatus {
        let running_count = self.workers.values().filter(|s| s.child.is_some()).count();
        let state = if self.paused && !self.workers.is_empty() {
            "paused"
        } else if running_count > 0 {
            "running"
        } else if self.last_error.is_some() {
            "error"
        } else {
            "stopped"
        };

        let first = self
            .workers
            .get("default")
            .or_else(|| self.workers.values().next());
        let active_title = if self.workers.len() > 1 {
            let count = self.workers.len().to_string();
            Some(tr_fmt(
                &settings.language,
                "status.displaysActive",
                "{count} displays active",
                &[("count", count.as_str())],
            ))
        } else {
            first.map(|s| s.title.clone())
        };

        let (stream_telemetry, active_bytes) = self.aggregate_stream_telemetry();

        SupervisorStatus {
            state: state.to_string(),
            active_path: first.map(|s| s.wallpaper_path.to_string_lossy().into_owned()),
            playing_paths: self
                .workers
                .values()
                .filter(|s| s.child.is_some())
                .map(|s| s.wallpaper_path.to_string_lossy().into_owned())
                .collect(),
            active_title,
            worker_count: running_count,
            pid: first.and_then(|s| s.child.as_ref().map(Child::id)),
            memory_mb: self.worker_memory_mb(),
            stream_telemetry,
            session_network_bytes: self.completed_network_bytes.saturating_add(active_bytes),
            paused: self.paused,
            muted: settings.muted,
            last_error: self.last_error.clone(),
        }
    }

    fn aggregate_stream_telemetry(&self) -> (Option<StreamTelemetry>, u64) {
        let mut active_bytes: u64 = 0;
        let mut primary: Option<StreamTelemetry> = None;
        for (key, slot) in &self.workers {
            let Ok(guard) = slot.telemetry.lock() else {
                continue;
            };
            let Some(ref tel) = *guard else {
                continue;
            };
            active_bytes = active_bytes.saturating_add(tel.session_bytes);
            if key == "default" || primary.is_none() {
                primary = Some(tel.clone());
            } else if let Some(ref mut acc) = primary {
                acc.speed_bps = acc.speed_bps.saturating_add(tel.speed_bps);
                acc.peak_speed_bps = acc.peak_speed_bps.max(tel.peak_speed_bps);
                acc.session_bytes = acc.session_bytes.saturating_add(tel.session_bytes);
            }
        }
        (primary, active_bytes)
    }

    fn spawn_worker_process(
        &mut self,
        monitor_key: &str,
        wallpaper_path: &Path,
        settings: &AppSettings,
        ready_event_name: Option<&str>,
        quiet: bool,
    ) -> Result<(Child, SharedTelemetry), String> {
        if !self.worker_exe.is_file() {
            let msg = format!(
                "Wallpaper worker `{}` not found. Build workspace with `cargo build --release -p frame-tools -p frame-ui`.",
                self.worker_exe.display()
            );
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        let (effective_volume, effective_muted) = settings.effective_audio_for_path(wallpaper_path);
        let mut cmd = Command::new(&self.worker_exe);
        cmd.arg("run-wallpaper")
            .arg(wallpaper_path)
            .arg("--no-tray")
            .arg("--fps")
            .arg(settings.target_fps.to_string())
            .arg("--volume")
            .arg(effective_volume.to_string());
        cmd.args(display_args(monitor_key));
        if monitor_key == "default" && settings.display_mode.eq_ignore_ascii_case("span") {
            #[cfg(windows)]
            cmd.arg("--span");
            #[cfg(target_os = "linux")]
            tracing::warn!("span mode is not supported on Linux; showing a copy per monitor");
        }
        if let Some(ev_name) = ready_event_name {
            cmd.arg("--ready-event").arg(ev_name);
        }
        if effective_muted || quiet {
            cmd.arg("--mute");
        } else {
            cmd.arg("--unmute");
        }
        if settings.high_perf_gpu {
            cmd.arg("--high-perf");
        }
        if let Some(we_assets) = &settings.we_assets_override {
            cmd.arg("--we-assets").arg(we_assets);
        }
        let stderr_stdio = open_worker_stderr_log()
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);
        // Spawn at normal CPU priority so initial `.tex` decoding and DX12 shader setup finish
        // as fast as possible; the worker drops itself to `BELOW_NORMAL_PRIORITY_CLASS` once
        // frame 1 has presented. Stream workers emit `frame-net:{json}` telemetry on stdout.
        let is_stream = frame_scene::is_stream_wallpaper_dir(wallpaper_path)
            || wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(frame_scene::STREAM_MANIFEST_FILE));
        cmd.stdin(Stdio::null())
            .stdout(if is_stream {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(stderr_stdio);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        #[cfg(target_os = "linux")]
        die_with_parent(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("Failed to launch wallpaper worker: {e}");
            self.last_error = Some(msg.clone());
            msg
        })?;
        let telemetry: SharedTelemetry = Arc::new(Mutex::new(None));
        if is_stream && let Some(stdout) = child.stdout.take() {
            let sink = Arc::clone(&telemetry);
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(tel) = StreamTelemetry::parse_line(&line)
                        && let Ok(mut guard) = sink.lock()
                    {
                        *guard = Some(tel);
                    }
                }
            });
        }
        if let Some(job) = &self.job {
            job.assign(&child);
        }
        Ok((child, telemetry))
    }

    /// Kills retiring workers that overlap `monitor_key` (`"default"` overlaps every display).
    /// A split all-displays worker stays for its other monitors.
    fn terminate_retiring_children(&mut self, monitor_key: &str) {
        for r in self.retiring.extract_if(.., |r| {
            monitor_key == "default"
                || (r.heirs.is_empty()
                    && (r.monitor_key == "default" || r.monitor_key == monitor_key))
        }) {
            terminate_child(r.child);
        }
    }

    fn terminate_all_children(&mut self) {
        self.terminate_retiring_children("default");
        let mut flushed: u64 = 0;
        for slot in self.workers.values_mut() {
            flushed = flushed.saturating_add(take_slot_bytes(&slot.telemetry));
            terminate_slot(slot);
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed);
    }
}

/// Connector names (Linux) or device names (Windows) of the attached monitors; empty when they
/// cannot be listed.
pub(crate) fn connected_monitors() -> BTreeSet<String> {
    frame_desktop_host::enumerate_monitors()
        .map(|ms| ms.into_iter().map(|m| m.device_name).collect())
        .unwrap_or_default()
}

fn take_slot_bytes(telemetry: &SharedTelemetry) -> u64 {
    telemetry
        .lock()
        .ok()
        .and_then(|mut g| g.take().map(|t| t.session_bytes))
        .unwrap_or(0)
}

fn worker_stderr_log_path() -> PathBuf {
    crate::logs_dir().join("worker-last.log")
}

fn open_worker_stderr_log() -> Option<std::fs::File> {
    let dir = crate::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(worker_stderr_log_path())
        .ok()
}

/// The `run-wallpaper` arguments that say which displays a worker covers. `"default"` means all of
/// them; without saying so the worker would narrow it to the default display.
fn display_args(monitor_key: &str) -> Vec<&str> {
    if monitor_key == "default" {
        vec!["--all-displays"]
    } else {
        vec!["--monitor", monitor_key]
    }
}

fn read_last_worker_error_line() -> Option<String> {
    let text = std::fs::read_to_string(worker_stderr_log_path()).ok()?;
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|line| {
            let trimmed = line.strip_prefix("Error:").unwrap_or(line).trim();
            shorten_error_line(trimmed)
        })
}

/// Cuts an error line longer than 160 bytes to at most 157, never inside a character.
fn shorten_error_line(line: &str) -> String {
    if line.len() <= 160 {
        return line.to_string();
    }
    let end = (0..=157).rfind(|&i| line.is_char_boundary(i)).unwrap_or(0);
    format!("{}…", &line[..end])
}

fn terminate_slot(slot: &mut WorkerSlot) {
    if let Some(child) = slot.child.take() {
        terminate_child(child);
    }
}

/// Stops a worker and reaps it.
#[cfg(windows)]
fn terminate_child(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl Default for WallpaperSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WallpaperSupervisor {
    fn drop(&mut self) {
        self.terminate_all_children();
        // Exiting first would cut the workers' clean shutdown short.
        #[cfg(target_os = "linux")]
        wait_for_stopping_workers();
    }
}

/// Resolves `frame-tools.exe` beside the current executable (with workspace target fallbacks).
#[cfg(windows)]
#[must_use]
pub fn resolve_worker_executable() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let nested = dir.join("bin").join("frame-tools.exe");
        if nested.is_file() {
            return nested;
        }
        let sibling = dir.join("frame-tools.exe");
        if sibling.is_file() {
            return sibling;
        }
        // Handle `target/<profile>/deps/` and `target/<profile>/build/<crate>/<hash>/out/` test binaries.
        for ancestor in dir.ancestors().skip(1).take(5) {
            let candidate = ancestor.join("frame-tools.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    #[cfg(debug_assertions)]
    {
        let debug = PathBuf::from("target/debug/frame-tools.exe");
        if debug.is_file() {
            return debug;
        }
    }
    let release = PathBuf::from("target/release/frame-tools.exe");
    if release.is_file() {
        return release;
    }
    PathBuf::from("target/debug/frame-tools.exe")
}

/// Resolves `frame-tools` beside the current executable or on the system (never the working
/// directory).
#[cfg(target_os = "linux")]
#[must_use]
pub fn resolve_worker_executable() -> PathBuf {
    crate::linux::process::resolve_worker_executable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_for_all_displays_says_so() {
        assert_eq!(display_args("default"), ["--all-displays"]);
        assert_eq!(display_args("DP-2"), ["--monitor", "DP-2"]);
    }

    #[test]
    fn long_error_lines_are_cut_at_a_character_boundary() {
        assert_eq!(shorten_error_line("short"), "short");
        let ascii = "a".repeat(200);
        assert_eq!(shorten_error_line(&ascii), format!("{}…", &ascii[..157]));
        // Byte 157 falls inside the two-byte letter.
        let cyrillic = "ы".repeat(100);
        assert_eq!(
            shorten_error_line(&cyrillic),
            format!("{}…", "ы".repeat(78))
        );
    }

    #[test]
    fn supervisor_initializes_job_object_and_reports_stopped_status() {
        let sup = WallpaperSupervisor::new();
        let settings = AppSettings::default();
        let st = sup.status(&settings);
        assert_eq!(st.state, "stopped");
        assert_eq!(st.worker_count, 0);
        assert!(st.pid.is_none());
        assert!(!st.paused);
    }

    #[cfg(target_os = "linux")]
    fn idle_child() -> Child {
        Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn idle child")
    }

    #[cfg(windows)]
    fn idle_child() -> Child {
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn idle child")
    }

    /// Supervisor with a replacement running and an old worker retiring on each of `keys`.
    fn supervisor_mid_handoff(keys: &[&str]) -> WallpaperSupervisor {
        let mut sup = WallpaperSupervisor::new();
        for key in keys {
            sup.workers.insert(
                key.to_string(),
                WorkerSlot {
                    monitor_key: key.to_string(),
                    wallpaper_path: PathBuf::new(),
                    title: String::new(),
                    child: Some(idle_child()),
                    telemetry: Arc::new(Mutex::new(None)),
                    quiet: false,
                },
            );
            let name = format!(
                "Local\\frame-rust-test-{}-{key}-{:p}",
                std::process::id(),
                &sup
            );
            sup.retiring.push(RetiringWorker {
                child: idle_child(),
                monitor_key: key.to_string(),
                ready_event: OwnedNamedEvent::create(&name),
                heirs: Vec::new(),
                started_at: Instant::now(),
            });
        }
        sup
    }

    #[test]
    fn only_wallpapers_with_a_live_worker_count_as_playing() {
        let mut sup = WallpaperSupervisor::new();
        for (key, child) in [("one", Some(idle_child())), ("two", None)] {
            sup.workers.insert(
                key.to_string(),
                WorkerSlot {
                    monitor_key: key.to_string(),
                    wallpaper_path: PathBuf::from(key),
                    title: String::new(),
                    child,
                    telemetry: Arc::new(Mutex::new(None)),
                    quiet: false,
                },
            );
        }
        sup.last_error = Some("two failed".to_string());

        let status = sup.status(&AppSettings::default());

        assert_eq!(status.playing_paths, ["one"]);
        sup.stop();
    }

    fn retiring_keys(sup: &WallpaperSupervisor) -> Vec<&str> {
        sup.retiring
            .iter()
            .map(|r| r.monitor_key.as_str())
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ready_signal_retires_only_its_own_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        let name = format!("Local\\frame-rust-test-ready-{}", std::process::id());
        sup.retiring[0].ready_event = OwnedNamedEvent::create(&name);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D1", "D2"]);
        frame_desktop_host::signal_named_event(&name);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D2"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_replacement_keeps_the_previous_wallpaper() {
        let mut sup = supervisor_mid_handoff(&["D1"]);
        let old = sup.retiring[0].child.id();
        sup.displaced.insert(
            old,
            Displaced {
                slot_key: "D1".into(),
                wallpaper_path: PathBuf::from("/old"),
                title: "old".into(),
                telemetry: Arc::default(),
                quiet: false,
            },
        );
        sup.workers.get_mut("D1").expect("slot").child =
            Some(Command::new("false").spawn().expect("spawn false"));
        for _ in 0..100 {
            thread::sleep(Duration::from_millis(10));
            if sup.poll() {
                break;
            }
        }
        assert!(sup.retiring.is_empty());
        assert_eq!(sup.active_path(), Some(Path::new("/old")));
        assert_eq!(sup.workers["D1"].child.as_ref().map(Child::id), Some(old));
        assert!(sup.last_error.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn ready_signal_retires_only_its_own_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D1", "D2"]);
        let event = sup.retiring[0].ready_event.as_ref().expect("event").0;
        // SAFETY: `event` is a live event handle owned by `sup.retiring[0]`.
        unsafe { windows::Win32::System::Threading::SetEvent(event) }.expect("signal");
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D2"]);
    }

    #[test]
    fn stale_retiring_cleanup_is_scoped_to_the_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.terminate_retiring_children("D2");
        assert_eq!(retiring_keys(&sup), ["D1"]);
        sup.terminate_retiring_children("default");
        assert!(sup.retiring.is_empty());
    }

    /// Supervisor showing `/a` on all displays, whose workers are `true` processes.
    #[cfg(target_os = "linux")]
    fn supervisor_on_all_displays() -> (WallpaperSupervisor, AppSettings) {
        let mut sup = WallpaperSupervisor::new();
        sup.worker_exe = PathBuf::from("/usr/bin/true");
        let settings = AppSettings::default();
        sup.apply_with_monitors("default", "/a".into(), None, &settings, &three())
            .expect("apply all");
        (sup, settings)
    }

    #[cfg(target_os = "linux")]
    fn three() -> BTreeSet<String> {
        ["D1", "D2", "D3"].map(String::from).into()
    }

    #[cfg(target_os = "linux")]
    fn shown(sup: &WallpaperSupervisor) -> Vec<(&str, &str)> {
        sup.workers
            .iter()
            .map(|(k, s)| (k.as_str(), s.wallpaper_path.to_str().expect("utf8")))
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn audible(sup: &WallpaperSupervisor, path: &str) -> usize {
        sup.workers
            .values()
            .filter(|s| !s.quiet && s.wallpaper_path == Path::new(path))
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn assigning_one_display_keeps_the_others_showing_what_they_had() {
        let (mut sup, settings) = supervisor_on_all_displays();
        // `true` has exited by now; the worker being replaced has to stay alive.
        sup.workers.get_mut("default").expect("slot").child = Some(idle_child());
        let old = sup.workers["default"].child.as_ref().map(Child::id);
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply one");
        assert_eq!(shown(&sup), [("D1", "/a"), ("D2", "/b"), ("D3", "/a")]);
        assert_eq!(audible(&sup, "/a"), 1);
        // The all-displays worker stays until every replacement is ready.
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["default"]);
        assert_eq!(Some(sup.retiring[0].child.id()), old);
        let waited: Vec<&str> = sup.retiring[0]
            .heirs
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(waited, ["D2", "D1", "D3"]);
        for (i, (_, event)) in sup.retiring[0].heirs.iter_mut().enumerate() {
            let name = format!("Local\\frame-rust-test-heir-{}-{i}", std::process::id());
            *event = OwnedNamedEvent::create(&name);
        }
        for i in 0..3 {
            assert_eq!(retiring_keys(&sup), ["default"]);
            frame_desktop_host::signal_named_event(&format!(
                "Local\\frame-rust-test-heir-{}-{i}",
                std::process::id()
            ));
            sup.poll_retiring();
        }
        assert!(sup.retiring.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn applying_again_during_a_split_keeps_the_all_displays_worker() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        sup.apply_with_monitors("D3", "/c".into(), None, &settings, &three())
            .expect("apply D3");
        assert!(retiring_keys(&sup).contains(&"default"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_display_given_the_same_wallpaper_adds_no_workers() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/a".into(), None, &settings, &three())
            .expect("apply one");
        assert_eq!(shown(&sup), [("default", "/a")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_wallpaper_on_three_displays_has_sound_once_even_after_that_one_changes() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        sup.apply_with_monitors("D1", "/c".into(), None, &settings, &three())
            .expect("apply D1");
        assert_eq!(shown(&sup), [("D1", "/c"), ("D2", "/b"), ("D3", "/a")]);
        assert_eq!(audible(&sup, "/a"), 1);
        assert_eq!(audible(&sup, "/b"), 1);
        sup.apply_with_monitors("default", "/a".into(), None, &settings, &three())
            .expect("apply all");
        assert_eq!(audible(&sup, "/a"), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_split_puts_the_all_displays_worker_back() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.workers.get_mut("default").expect("slot").child = Some(idle_child());
        let old = sup.workers["default"].child.as_ref().map(Child::id);
        sup.worker_exe = PathBuf::from("/usr/bin/false");
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("spawn");
        for _ in 0..100 {
            thread::sleep(Duration::from_millis(10));
            sup.poll();
            if sup.workers.contains_key("default") {
                break;
            }
        }
        assert_eq!(shown(&sup), [("default", "/a")]);
        assert_eq!(sup.workers["default"].child.as_ref().map(Child::id), old);
        assert!(sup.retiring.is_empty());
    }
}
