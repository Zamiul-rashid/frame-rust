//! Persistent user configuration (`%APPDATA%\frame-rust\settings.json`) with atomic writes.
//!
//! Stores global engine preferences (FPS, audio volume/mute, pause policy, GPU preference,
//! extra library folders) alongside per-monitor wallpaper assignments and per-wallpaper
//! `project.json` user property overrides.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current configuration schema version.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// Per-wallpaper playback audio override stored under `AppSettings::wallpaper_audio`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WallpaperAudioOverride {
    /// Mute this specific wallpaper's audio/music while keeping global audio unmuted.
    #[serde(default)]
    pub muted: bool,
    /// Optional per-wallpaper volume percentage (`0..=100`); `None` inherits `master_volume`.
    #[serde(default)]
    pub volume: Option<u8>,
}

/// Action to take when a specific Windows application (`.exe`) is in the foreground.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppRuleAction {
    /// Pause wallpaper rendering and audio while this app is focused.
    #[default]
    Pause,
    /// Keep wallpaper running even if this app is maximized or fullscreen.
    KeepRunning,
    /// Keep wallpaper rendering but mute its audio while this app is focused.
    Mute,
}

/// Per-application playback/audio rule (matched case-insensitively by `.exe` filename).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppRule {
    /// Executable basename (e.g. `"chrome.exe"`, `"obs64.exe"`, `"vlc.exe"`).
    pub exe_name: String,
    /// Rule behavior when this application is in the foreground.
    #[serde(default)]
    pub action: AppRuleAction,
}

fn default_alignment() -> String {
    "cover".to_string()
}

const fn default_playback_speed() -> f32 {
    1.0
}

/// Per-wallpaper display alignment and playback speed override.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallpaperDisplayOverride {
    /// Aspect-ratio framing mode (`"cover"`, `"contain"`, `"stretch"`, `"center"`).
    #[serde(default = "default_alignment")]
    pub alignment: String,
    /// Playback / animation speed multiplier (`0.25..=2.0`, default `1.0`).
    #[serde(default = "default_playback_speed")]
    pub playback_speed: f32,
}

impl Default for WallpaperDisplayOverride {
    fn default() -> Self {
        Self {
            alignment: default_alignment(),
            playback_speed: default_playback_speed(),
        }
    }
}

/// User-defined named wallpaper playlist for automatic rotation and Next Wallpaper shortcuts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NamedPlaylist {
    /// Stable unique playlist identifier.
    pub id: String,
    /// User-visible playlist name.
    pub name: String,
    /// Normalized wallpaper keys (`normalize_wallpaper_key`) belonging to this playlist.
    #[serde(default)]
    pub items: Vec<String>,
}

/// Wallpaper assignment and per-wallpaper user property overrides for one display.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MonitorWallpaperAssignment {
    /// Directory (or direct entry file) of the assigned wallpaper.
    pub wallpaper_path: PathBuf,
    /// Optional user overrides for `project.json` `general.properties` (key -> JSON value).
    #[serde(default)]
    pub property_overrides: BTreeMap<String, Value>,
}

/// Top-level persistent `frame-rust` configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Schema version for forward migrations.
    pub version: u32,
    /// UI language code (`"auto"` on first launch, then `"en"`, `"zh-CN"`, or `"tr"`).
    pub language: String,
    /// Quality preset identifier (`"low"`, `"medium"`, `"high"`, `"ultra"`, or `"custom"`).
    pub quality_preset: String,
    /// Target live wallpaper framerate (`1..=240`, default `30`).
    pub target_fps: u32,
    /// Off-screen render resolution scale percentage (`50`, `75`, or `100`, default `100`).
    pub render_scale_percent: u8,
    /// Particle density / count percentage (`25..=100`, default `100`).
    pub particle_density_percent: u8,
    /// Enable scene post-processing bloom (`general.bloom`, default `true`).
    pub bloom_enabled: bool,
    /// Real-time 3D shadow map quality (`"off"`, `"medium"`, or `"high"`, default `"high"`).
    pub shadow_quality: String,
    /// Enable planar 3D floor reflections (`_rt_Reflection`, default `true`).
    pub reflections_enabled: bool,
    /// Enable on-demand half-res 3D screen-space ambient occlusion (`SCENESSAO`, default `true`).
    pub ssao_enabled: bool,
    /// Master volume percentage (`0..=100`, default `100`).
    pub master_volume: u8,
    /// Global audio mute toggle (default `false`).
    pub muted: bool,
    /// Pause rendering and sound when a fullscreen application covers a monitor.
    pub pause_on_fullscreen: bool,
    /// Pause rendering and sound when a maximized window covers a monitor.
    pub pause_on_maximized: bool,
    /// Pause when Windows Battery Saver is active.
    pub pause_on_battery_saver: bool,
    /// Pause whenever running on laptop battery power (`ACLineStatus == 0`), even without Battery Saver.
    pub pause_on_battery: bool,
    /// Unload scene GPU resources (`wgpu` textures, render targets, swapchain) after 2s of pause
    /// to return VRAM to idle for fullscreen games ("Stop (free memory)" mode, issue #27).
    #[serde(default)]
    pub pause_free_memory: bool,
    /// Automatically mute wallpaper audio whenever another application is actively playing sound.
    pub mute_on_other_audio: bool,
    /// Multi-monitor layout mode (`"per_monitor"`, `"clone"`, or `"span"`).
    pub display_mode: String,
    /// Persistent default target monitor scope (`"default"` for All Displays, or a Windows
    /// display device name such as `\\.\DISPLAY1`).
    pub default_monitor: String,
    /// Enable system-wide global hotkeys (`Ctrl+Alt+P` pause, `Ctrl+Alt+M` mute, `Ctrl+Alt+N` next).
    pub global_hotkeys_enabled: bool,
    /// Per-application foreground rules (e.g., `Pause`, `KeepRunning`, `Mute` by `.exe` name).
    #[serde(default)]
    pub app_rules: Vec<AppRule>,
    /// Prefer high-performance discrete GPU instead of `LowPower` iGPU (default `false`).
    pub high_perf_gpu: bool,
    /// Let web wallpapers redirect themselves to an `https://` website (default `false`). Only the
    /// Linux web host reads this; it is omitted from the settings file while `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_web_redirects: bool,
    /// Minimize UI window to system tray instead of exiting when clicking Close (`X`, default `true`).
    pub close_to_tray: bool,
    /// Launch `frame-ui --minimized` automatically when signing into Windows (default `false`).
    pub start_with_windows: bool,
    /// Automatically check GitHub Releases for newer `frame-rust` versions on startup (default `true`).
    pub check_for_updates: bool,
    /// Whether the user has completed or skipped the first-run setup wizard.
    pub onboarding_completed: bool,
    /// Whether the user has dismissed the Steam Workshop first-visit info guide.
    pub workshop_notice_dismissed: bool,
    /// Automatic playlist wallpaper rotation interval in minutes (`0` = disabled).
    pub playlist_interval_minutes: u32,
    /// Rotate only through Favorite wallpapers when playlist auto-cycle is enabled.
    pub playlist_favorites_only: bool,
    /// Pick next playlist wallpaper randomly instead of sequentially.
    pub playlist_shuffle: bool,
    /// Favorite wallpaper normalized keys (`normalize_wallpaper_key`).
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Optional manual override for Wallpaper Engine's `assets/` directory.
    pub we_assets_override: Option<PathBuf>,
    /// Additional user wallpaper folders scanned alongside Steam Workshop.
    pub extra_library_dirs: Vec<PathBuf>,
    /// Standalone external wallpaper files/folders imported directly by the user
    /// (`.mp4`, `.mkv`, `.webm`, `.gif`, `.png`, `.jpg`, `.html`, `.exe`, `scene.pkg`).
    #[serde(default)]
    pub imported_wallpapers: Vec<PathBuf>,
    /// Per-monitor wallpaper assignments keyed by Windows display device name
    /// (e.g. `\\.\DISPLAY1`) or `"default"` fallback.
    pub monitors: BTreeMap<String, MonitorWallpaperAssignment>,
    /// What a monitor without an entry in `monitors` shows: the all-displays wallpaper from
    /// before one display was given its own. Covers monitors that are plugged in later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_monitors: Option<MonitorWallpaperAssignment>,
    /// Persistent per-wallpaper user property overrides keyed by normalized wallpaper path
    /// (lowercase forward-slash path) so customizations survive switching between wallpapers.
    #[serde(default)]
    pub wallpaper_properties: BTreeMap<String, BTreeMap<String, Value>>,
    /// Persistent per-wallpaper playback audio overrides (mute & optional volume) keyed by
    /// normalized wallpaper path.
    #[serde(default)]
    pub wallpaper_audio: BTreeMap<String, WallpaperAudioOverride>,
    /// Persistent per-wallpaper alignment and playback speed overrides keyed by normalized path.
    #[serde(default)]
    pub wallpaper_display: BTreeMap<String, WallpaperDisplayOverride>,
    /// Custom user-created named wallpaper playlists.
    #[serde(default)]
    pub playlists: Vec<NamedPlaylist>,
    /// Currently selected named playlist ID used for rotation and Next Wallpaper (if any).
    #[serde(default)]
    pub active_playlist_id: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_SCHEMA_VERSION,
            language: "auto".to_string(),
            quality_preset: "high".to_string(),
            target_fps: 30,
            render_scale_percent: 100,
            particle_density_percent: 100,
            bloom_enabled: true,
            shadow_quality: "high".to_string(),
            reflections_enabled: true,
            ssao_enabled: true,
            master_volume: 100,
            muted: false,
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            pause_on_battery_saver: true,
            pause_on_battery: false,
            pause_free_memory: false,
            mute_on_other_audio: false,
            display_mode: "per_monitor".to_string(),
            default_monitor: "default".to_string(),
            global_hotkeys_enabled: true,
            app_rules: Vec::new(),
            high_perf_gpu: false,
            allow_web_redirects: false,
            close_to_tray: true,
            start_with_windows: false,
            check_for_updates: true,
            onboarding_completed: false,
            workshop_notice_dismissed: false,
            playlist_interval_minutes: 0,
            playlist_favorites_only: false,
            playlist_shuffle: true,
            favorites: Vec::new(),
            we_assets_override: None,
            extra_library_dirs: Vec::new(),
            imported_wallpapers: Vec::new(),
            monitors: BTreeMap::new(),
            other_monitors: None,
            wallpaper_properties: BTreeMap::new(),
            wallpaper_audio: BTreeMap::new(),
            wallpaper_display: BTreeMap::new(),
            playlists: Vec::new(),
            active_playlist_id: None,
        }
    }
}

impl AppSettings {
    /// Returns the default per-user configuration path.
    #[must_use]
    #[cfg(not(target_os = "linux"))]
    pub fn default_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return PathBuf::from(appdata)
                .join("frame-rust")
                .join("settings.json");
        }
        PathBuf::from("frame-rust-settings.json")
    }

    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn default_path() -> PathBuf {
        crate::linux_paths::config_home()
            .map(|p| p.join("frame-rust/settings.json"))
            .unwrap_or_else(|| PathBuf::from("frame-rust-settings.json"))
    }

    /// Loads settings from `path`, returning [`Self::default`] if the file does not exist yet.
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read settings `{}`: {e}", path.display()))?;
        let mut parsed: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse settings `{}`: {e}", path.display()))?;
        parsed.sanitize();
        Ok(parsed)
    }

    /// Like [`Self::load_or_default`], but a file whose contents cannot be parsed (damaged or
    /// empty) is renamed to `<name>.bad` (`.bad.1`, ... if taken) and the defaults are
    /// returned together with that backup path.
    ///
    /// A file that cannot be read, or cannot be moved aside, is left untouched and is an
    /// error.
    pub fn load_or_recover(path: &Path) -> Result<(Self, Option<PathBuf>), String> {
        if !path.is_file() {
            return Ok((Self::default(), None));
        }
        let raw = fs::read(path)
            .map_err(|e| format!("failed to read settings `{}`: {e}", path.display()))?;
        // Some editors prepend a UTF-8 byte order mark.
        let json = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        match serde_json::from_slice::<Self>(json) {
            Ok(mut parsed) => {
                parsed.sanitize();
                Ok((parsed, None))
            }
            Err(err) => {
                let backup = unused_backup_path(path);
                fs::rename(path, &backup).map_err(|e| {
                    format!(
                        "failed to parse settings `{}` ({err}) and to move it aside: {e}",
                        path.display()
                    )
                })?;
                Ok((Self::default(), Some(backup)))
            }
        }
    }

    /// Serializes these settings as pretty-printed JSON.
    pub fn to_pretty_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("failed to serialize settings: {e}"))
    }

    /// Saves settings atomically (`write .tmp` -> `rename`) so a crash never leaves half-written JSON.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir `{}`: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize settings: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json).map_err(|e| {
            format!(
                "failed to write temp settings `{}`: {e}",
                tmp_path.display()
            )
        })?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("failed to commit settings `{}`: {e}", path.display()))?;
        Ok(())
    }

    /// Resolves the persistent global default monitor scope (`"default"` for All Displays,
    /// or a specific Windows display device name like `\\.\DISPLAY1`).
    #[must_use]
    pub fn resolved_default_monitor(&self) -> &str {
        let trimmed = self.default_monitor.trim();
        if trimmed.is_empty() {
            "default"
        } else {
            trimmed
        }
    }

    /// Assigns `wallpaper_path` to `monitor_key` (e.g. `\\.\DISPLAY1` or `"default"`), preserving
    /// existing property overrides if the same wallpaper is re-assigned.
    pub fn set_monitor_wallpaper(
        &mut self,
        monitor_key: impl Into<String>,
        wallpaper_path: PathBuf,
    ) {
        let key = monitor_key.into();
        let entry = self.monitors.entry(key).or_default();
        if entry.wallpaper_path != wallpaper_path {
            entry.wallpaper_path = wallpaper_path;
            entry.property_overrides.clear();
        }
    }

    /// Assigns `wallpaper_path` to `monitor_key` without changing what any other monitor shows.
    ///
    /// `"default"` replaces every assignment. A single monitor first turns the all-displays
    /// assignment into one entry per `connected` monitor, property overrides included, and
    /// keeps it in [`Self::other_monitors`] for monitors that are not connected now. Nothing
    /// changes if all displays already show `wallpaper_path`.
    pub fn assign_wallpaper(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        connected: &BTreeSet<String>,
    ) {
        if monitor_key == "default" {
            self.monitors.clear();
            self.other_monitors = None;
        } else if let Some(all) = self.monitors.get("default") {
            if all.wallpaper_path == wallpaper_path {
                return;
            }
            let all = all.clone();
            self.monitors.remove("default");
            for monitor in connected {
                self.monitors.insert(monitor.clone(), all.clone());
            }
            self.other_monitors = Some(all);
        }
        self.set_monitor_wallpaper(monitor_key, wallpaper_path);
    }

    /// The wallpapers to run with the `connected` monitors: every saved assignment whose file
    /// exists, plus [`Self::other_monitors`] on connected monitors without one. A `"default"`
    /// assignment covers all monitors, so nothing is added to it.
    #[must_use]
    pub fn worker_assignments(&self, connected: &BTreeSet<String>) -> BTreeMap<String, PathBuf> {
        let others = self
            .other_monitors
            .as_ref()
            .filter(|_| !self.monitors.contains_key("default"));
        others
            .into_iter()
            .flat_map(|a| connected.iter().map(move |m| (m, a)))
            .filter(|(m, _)| !self.monitors.contains_key(*m))
            .chain(&self.monitors)
            .filter(|(_, a)| a.wallpaper_path.exists())
            .map(|(k, a)| (k.clone(), a.wallpaper_path.clone()))
            .collect()
    }

    /// Resolves the assignment for `monitor_device`, falling back to `"default"` and then to
    /// [`Self::other_monitors`].
    #[must_use]
    pub fn assignment_for_monitor(
        &self,
        monitor_device: &str,
    ) -> Option<&MonitorWallpaperAssignment> {
        self.monitors
            .get(monitor_device)
            .or_else(|| self.monitors.get("default"))
            .or(self.other_monitors.as_ref())
    }

    /// Returns merged user property overrides for `wallpaper_path` (checking both
    /// `wallpaper_properties` and any matching monitor assignment).
    #[must_use]
    pub fn property_overrides_for_path(&self, wallpaper_path: &Path) -> BTreeMap<String, Value> {
        let key = normalize_wallpaper_key(wallpaper_path);
        let mut merged = BTreeMap::new();
        for assignment in self.other_monitors.iter().chain(self.monitors.values()) {
            if normalize_wallpaper_key(&assignment.wallpaper_path) == key {
                for (k, v) in &assignment.property_overrides {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(saved) = self.wallpaper_properties.get(&key) {
            for (k, v) in saved {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged
    }

    /// Saves per-wallpaper property overrides for `wallpaper_path` and mirrors them onto
    /// any monitor currently assigned to that wallpaper.
    pub fn set_property_overrides_for_path(
        &mut self,
        wallpaper_path: &Path,
        overrides: BTreeMap<String, Value>,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        if overrides.is_empty() {
            self.wallpaper_properties.remove(&key);
        } else {
            self.wallpaper_properties
                .insert(key.clone(), overrides.clone());
        }
        for assignment in self
            .monitors
            .values_mut()
            .chain(self.other_monitors.as_mut())
        {
            if normalize_wallpaper_key(&assignment.wallpaper_path) == key {
                assignment.property_overrides = overrides.clone();
            }
        }
    }

    /// Returns the saved per-wallpaper audio override for `wallpaper_path` (default unmuted / inherit volume).
    #[must_use]
    pub fn audio_override_for_path(&self, wallpaper_path: &Path) -> WallpaperAudioOverride {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_audio.get(&key).cloned().unwrap_or_default()
    }

    /// Saves per-wallpaper audio mute and optional volume override for `wallpaper_path`.
    pub fn set_audio_override_for_path(
        &mut self,
        wallpaper_path: &Path,
        muted: bool,
        volume: Option<u8>,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        let clamped_vol = volume.map(|v| v.min(100));
        if !muted && clamped_vol.is_none() {
            self.wallpaper_audio.remove(&key);
        } else {
            self.wallpaper_audio.insert(
                key,
                WallpaperAudioOverride {
                    muted,
                    volume: clamped_vol,
                },
            );
        }
    }

    /// Resolves effective `(volume_0_to_100, muted)` for `wallpaper_path`, merging global and
    /// per-wallpaper audio settings.
    #[must_use]
    pub fn effective_audio_for_path(&self, wallpaper_path: &Path) -> (u8, bool) {
        let ov = self.audio_override_for_path(wallpaper_path);
        let eff_vol = ov.volume.unwrap_or(self.master_volume).min(100);
        let eff_muted = self.muted || ov.muted || eff_vol == 0;
        (eff_vol, eff_muted)
    }

    /// Returns the saved per-wallpaper alignment & playback speed override (default `cover`, `1.0`).
    #[must_use]
    pub fn display_override_for_path(&self, wallpaper_path: &Path) -> WallpaperDisplayOverride {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_display
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the saved per-wallpaper display override only if the user explicitly configured one.
    #[must_use]
    pub fn explicit_display_override_for_path(
        &self,
        wallpaper_path: &Path,
    ) -> Option<WallpaperDisplayOverride> {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_display.get(&key).cloned()
    }

    /// Saves per-wallpaper alignment (`"cover"|"contain"|"stretch"|"center"`) and playback speed
    /// (`0.25..=2.0`) override.
    pub fn set_display_override_for_path(
        &mut self,
        wallpaper_path: &Path,
        alignment: &str,
        playback_speed: f32,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        let norm_align = normalize_alignment(alignment);
        let clamped_speed = if playback_speed.is_finite() {
            playback_speed.clamp(0.25, 2.0)
        } else {
            1.0
        };
        self.wallpaper_display.insert(
            key,
            WallpaperDisplayOverride {
                alignment: norm_align,
                playback_speed: clamped_speed,
            },
        );
    }

    /// Toggles `wallpaper_path` in the persistent favorites list and returns the new favorite state.
    pub fn toggle_favorite(&mut self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        if let Some(pos) = self.favorites.iter().position(|k| k == &key) {
            self.favorites.remove(pos);
            false
        } else {
            self.favorites.push(key);
            true
        }
    }

    /// Returns `true` if `wallpaper_path` is marked as a favorite.
    #[must_use]
    pub fn is_favorite(&self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.favorites.iter().any(|k| k == &key)
    }

    /// Adds a standalone external wallpaper file or folder to `imported_wallpapers` (deduplicated).
    pub fn add_imported_wallpaper(&mut self, path: PathBuf) -> bool {
        let key = normalize_wallpaper_key(&path);
        if self
            .imported_wallpapers
            .iter()
            .any(|p| normalize_wallpaper_key(p) == key)
        {
            return false;
        }
        self.imported_wallpapers.push(path);
        true
    }

    /// Removes an imported external wallpaper entry by path.
    pub fn remove_imported_wallpaper(&mut self, path: &Path) -> bool {
        let key = normalize_wallpaper_key(path);
        let before = self.imported_wallpapers.len();
        self.imported_wallpapers
            .retain(|p| normalize_wallpaper_key(p) != key);
        self.imported_wallpapers.len() != before
    }

    /// Clamps numeric fields and normalizes quality/shadow strings into valid ranges.
    pub fn sanitize(&mut self) {
        let language = self.language.trim().to_ascii_lowercase();
        self.language = match language.as_str() {
            "auto" => "auto".to_string(),
            "zh-cn" | "zh_cn" | "zh" | "zh-hans" => "zh-CN".to_string(),
            "tr" | "tr-tr" | "tr_tr" => "tr".to_string(),
            _ => "en".to_string(),
        };
        self.target_fps = self.target_fps.clamp(1, 240);
        self.render_scale_percent = self.render_scale_percent.clamp(50, 100);
        self.particle_density_percent = self.particle_density_percent.clamp(25, 100);
        let qp = self.quality_preset.to_ascii_lowercase();
        self.quality_preset = match qp.as_str() {
            "low" | "medium" | "high" | "ultra" | "custom" => qp,
            _ => "high".to_string(),
        };
        let sq = self.shadow_quality.to_ascii_lowercase();
        self.shadow_quality = match sq.as_str() {
            "off" | "medium" | "high" => sq,
            _ => "high".to_string(),
        };
        self.master_volume = self.master_volume.min(100);
        for ov in self.wallpaper_audio.values_mut() {
            if let Some(v) = ov.volume.as_mut() {
                *v = (*v).min(100);
            }
        }
        let dm = self.display_mode.to_ascii_lowercase();
        self.display_mode = match dm.as_str() {
            "per_monitor" | "clone" | "span" => dm,
            _ => "per_monitor".to_string(),
        };
        for ov in self.wallpaper_display.values_mut() {
            ov.alignment = normalize_alignment(&ov.alignment);
            ov.playback_speed = if ov.playback_speed.is_finite() {
                ov.playback_speed.clamp(0.25, 2.0)
            } else {
                1.0
            };
        }
        let mut seen_exes = std::collections::HashSet::new();
        let mut clean_rules = Vec::with_capacity(self.app_rules.len());
        for rule in self.app_rules.drain(..) {
            let exe = normalize_exe_name(&rule.exe_name);
            if !exe.is_empty() && seen_exes.insert(exe.clone()) {
                clean_rules.push(AppRule {
                    exe_name: exe,
                    action: rule.action,
                });
            }
        }
        self.app_rules = clean_rules;
        self.playlists
            .retain(|pl| !pl.id.trim().is_empty() && !pl.name.trim().is_empty());
        for pl in &mut self.playlists {
            pl.id = pl.id.trim().to_string();
            pl.name = pl.name.trim().to_string();
            let mut seen = std::collections::HashSet::new();
            pl.items.retain(|k| {
                let norm = normalize_playlist_item(k);
                !norm.is_empty() && seen.insert(norm)
            });
            for k in &mut pl.items {
                *k = normalize_playlist_item(k);
            }
        }
        if let Some(ref active_id) = self.active_playlist_id
            && !self.playlists.iter().any(|p| &p.id == active_id)
        {
            self.active_playlist_id = None;
        }
        let dm = self.default_monitor.trim().to_string();
        self.default_monitor = if dm.is_empty() {
            "default".to_string()
        } else {
            dm
        };
        if self.version == 0 {
            self.version = SETTINGS_SCHEMA_VERSION;
        }
    }
}

fn normalize_alignment(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "contain" | "fit" => "contain".to_string(),
        "stretch" => "stretch".to_string(),
        "center" | "unscaled" => "center".to_string(),
        _ => "cover".to_string(),
    }
}

/// First of `<path>.bad`, `<path>.bad.1`, ... that nothing exists at.
fn unused_backup_path(path: &Path) -> PathBuf {
    let mut base = path.as_os_str().to_os_string();
    base.push(".bad");
    let mut candidate = PathBuf::from(&base);
    let mut n = 0u32;
    while candidate.symlink_metadata().is_ok() {
        n += 1;
        let mut numbered = base.clone();
        numbered.push(format!(".{n}"));
        candidate = PathBuf::from(numbered);
    }
    candidate
}

fn normalize_exe_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        return String::new();
    }
    // Linux program names have no suffix. A `.exe` from an older rule or a Wine program is
    // dropped; matching ignores it there.
    #[cfg(target_os = "linux")]
    return base.strip_suffix(".exe").unwrap_or(&base).to_string();
    #[cfg(not(target_os = "linux"))]
    if base.ends_with(".exe") {
        base
    } else {
        format!("{base}.exe")
    }
}

fn normalize_playlist_item(path: &str) -> String {
    #[cfg(target_os = "linux")]
    {
        normalize_wallpaper_key(Path::new(path))
    }
    #[cfg(not(target_os = "linux"))]
    {
        path.trim().replace('\\', "/").to_ascii_lowercase()
    }
}

/// Normalizes a filesystem path into a lookup key, preserving native path casing on Linux.
#[must_use]
pub fn normalize_wallpaper_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(target_os = "linux")]
    {
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() && raw.starts_with('/') {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let trimmed = raw.trim().trim_end_matches(['\\', '/']).replace('\\', "/");
        trimmed.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_redirect_setting_is_off_by_default_and_round_trips() {
        let mut cfg = AppSettings::default();
        let off = serde_json::to_string(&cfg).expect("serialize");
        assert!(!off.contains("allow_web_redirects"));
        let loaded: AppSettings = serde_json::from_str(&off).expect("missing value");
        assert!(!loaded.allow_web_redirects);
        cfg.allow_web_redirects = true;
        let on = serde_json::to_string(&cfg).expect("serialize");
        let loaded: AppSettings = serde_json::from_str(&on).expect("deserialize");
        assert_eq!(loaded, cfg);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preserves_linux_wallpaper_path_identity() {
        let mut cfg = AppSettings::default();
        let upper = Path::new("/Wallpapers/Cat");
        let lower = Path::new("/Wallpapers/cat");
        cfg.set_audio_override_for_path(upper, true, Some(25));
        cfg.set_audio_override_for_path(lower, false, Some(75));
        assert_eq!(cfg.effective_audio_for_path(upper), (25, true));
        assert_eq!(cfg.effective_audio_for_path(lower), (75, false));
        assert_eq!(
            normalize_wallpaper_key(Path::new("/Wallpapers/ A\\B /")),
            "/Wallpapers/ A\\B "
        );
        assert_eq!(normalize_wallpaper_key(Path::new("/")), "/");
        cfg.playlists.push(NamedPlaylist {
            id: "test".into(),
            name: "Test".into(),
            items: vec![
                "/Wallpapers/Cat".into(),
                "/Wallpapers/cat".into(),
                "/Wallpapers/Cat".into(),
            ],
        });
        cfg.sanitize();
        assert_eq!(
            cfg.playlists[0].items,
            vec!["/Wallpapers/Cat", "/Wallpapers/cat"]
        );
    }

    #[test]
    fn round_trips_settings_atomically_and_clamps_invalid_values() {
        let tmp = std::env::temp_dir().join("frame_rust_settings_roundtrip_test.json");
        let _ = fs::remove_file(&tmp);

        let mut cfg = AppSettings {
            target_fps: 60,
            master_volume: 45,
            muted: false,
            default_monitor: r"\\.\DISPLAY1".to_string(),
            ..AppSettings::default()
        };
        cfg.set_monitor_wallpaper(r"\\.\DISPLAY1", PathBuf::from(r"C:\Wallpapers\cat"));
        cfg.monitors
            .get_mut(r"\\.\DISPLAY1")
            .unwrap()
            .property_overrides
            .insert("rain".to_string(), Value::Bool(false));

        cfg.save(&tmp).expect("atomic save");
        let loaded = AppSettings::load_or_default(&tmp).expect("load saved");
        assert_eq!(loaded, cfg);
        assert_eq!(
            loaded
                .assignment_for_monitor(r"\\.\DISPLAY1")
                .unwrap()
                .property_overrides
                .get("rain"),
            Some(&Value::Bool(false))
        );

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn per_wallpaper_audio_override_merges_with_global_settings() {
        let mut cfg = AppSettings {
            master_volume: 80,
            muted: false,
            ..AppSettings::default()
        };
        let wp = Path::new(r"C:\Wallpapers\music_cat");
        assert_eq!(cfg.effective_audio_for_path(wp), (80, false));

        cfg.set_audio_override_for_path(wp, true, Some(35));
        assert_eq!(cfg.effective_audio_for_path(wp), (35, true));

        cfg.set_audio_override_for_path(wp, false, Some(35));
        assert_eq!(cfg.effective_audio_for_path(wp), (35, false));

        cfg.muted = true;
        assert_eq!(cfg.effective_audio_for_path(wp), (35, true));

        cfg.set_audio_override_for_path(wp, false, None);
        assert!(cfg.wallpaper_audio.is_empty());
    }

    #[test]
    fn sanitizes_app_rules_display_overrides_and_playlists() {
        let mut cfg = AppSettings {
            display_mode: "SPAN".to_string(),
            pause_on_battery: true,
            mute_on_other_audio: true,
            app_rules: vec![
                AppRule {
                    exe_name: r"C:\Program Files\Chrome\Chrome.exe".to_string(),
                    action: AppRuleAction::KeepRunning,
                },
                AppRule {
                    exe_name: "chrome".to_string(),
                    action: AppRuleAction::Pause,
                },
                AppRule {
                    exe_name: "vlc".to_string(),
                    action: AppRuleAction::Mute,
                },
            ],
            playlists: vec![NamedPlaylist {
                id: "night".to_string(),
                name: "Night Chill".to_string(),
                items: vec![
                    r"C:\WP\A".to_string(),
                    "c:/wp/a".to_string(),
                    "c:/wp/b".to_string(),
                ],
            }],
            active_playlist_id: Some("missing".to_string()),
            ..AppSettings::default()
        };
        let wp = Path::new(r"C:\WP\A");
        cfg.set_display_override_for_path(wp, "fit", 3.5);
        cfg.sanitize();

        assert_eq!(cfg.display_mode, "span");
        assert_eq!(cfg.app_rules.len(), 2);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.app_rules[0].exe_name, "chrome.exe");
        #[cfg(target_os = "linux")]
        assert_eq!(cfg.app_rules[0].exe_name, "chrome");
        assert_eq!(cfg.app_rules[0].action, AppRuleAction::KeepRunning);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.app_rules[1].exe_name, "vlc.exe");
        #[cfg(target_os = "linux")]
        assert_eq!(cfg.app_rules[1].exe_name, "vlc");
        assert_eq!(cfg.app_rules[1].action, AppRuleAction::Mute);

        let disp = cfg.display_override_for_path(wp);
        assert_eq!(disp.alignment, "contain");
        assert!((disp.playback_speed - 2.0).abs() < 1e-5);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.playlists[0].items, vec!["c:/wp/a", "c:/wp/b"]);
        #[cfg(target_os = "linux")]
        assert_eq!(
            cfg.playlists[0].items,
            vec![r"C:\WP\A", "c:/wp/a", "c:/wp/b"]
        );
        assert!(cfg.active_playlist_id.is_none());

        cfg.set_display_override_for_path(wp, "cover", 1.0);
        let explicit = cfg.explicit_display_override_for_path(wp).unwrap();
        assert_eq!(explicit.alignment, "cover");
        assert!((explicit.playback_speed - 1.0).abs() < 1e-5);
    }

    #[test]
    fn old_settings_without_language_use_system_default_and_zh_cn_persists() {
        let legacy: AppSettings = serde_json::from_str(r#"{"target_fps": 45}"#).unwrap();
        assert_eq!(legacy.language, "auto");

        let mut cfg = AppSettings {
            language: "zh-cn".to_string(),
            ..AppSettings::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.language, "zh-CN");
        let roundtrip: AppSettings = serde_json::from_str(&cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(roundtrip.language, "zh-CN");

        let mut tr_cfg = AppSettings {
            language: "tr-TR".to_string(),
            ..AppSettings::default()
        };
        tr_cfg.sanitize();
        assert_eq!(tr_cfg.language, "tr");
        let tr_roundtrip: AppSettings =
            serde_json::from_str(&tr_cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(tr_roundtrip.language, "tr");

        let mut invalid = AppSettings {
            language: "français".to_string(),
            ..AppSettings::default()
        };
        invalid.sanitize();
        assert_eq!(invalid.language, "en");
    }

    #[test]
    fn damaged_settings_are_kept_aside_and_never_overwrite_a_backup() {
        let dir = std::env::temp_dir().join(format!("frame-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let load = || AppSettings::load_or_recover(&path).unwrap();
        assert_eq!(load().1, None);
        for (body, name) in [
            (&b"garbage{{"[..], "settings.json.bad"),
            (b"", "settings.json.bad.1"),
            (b"\xff\xfe\x00", "settings.json.bad.2"),
        ] {
            fs::write(&path, body).unwrap();
            let (loaded, backup) = load();
            assert_eq!(loaded.language, AppSettings::default().language);
            assert_eq!(backup, Some(dir.join(name)));
            assert_eq!(fs::read(dir.join(name)).unwrap(), body);
            assert!(!path.exists());
        }
        fs::write(&path, "\u{feff}{\"language\": \"tr\"}").unwrap();
        let (loaded, backup) = load();
        assert_eq!((loaded.language.as_str(), backup), ("tr", None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_settings_are_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("frame-unreadable-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads any file, so there is nothing to check then.
        if fs::read(&path).is_err() {
            assert!(AppSettings::load_or_recover(&path).is_err());
            assert!(path.exists() && !dir.join("settings.json.bad").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    fn connected(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    fn shown(cfg: &AppSettings, monitor: &str) -> Option<PathBuf> {
        cfg.assignment_for_monitor(monitor)
            .map(|a| a.wallpaper_path.clone())
    }

    fn all_displays(path: &str) -> AppSettings {
        let mut cfg = AppSettings::default();
        cfg.set_monitor_wallpaper("default", PathBuf::from(path));
        cfg.monitors
            .get_mut("default")
            .expect("default")
            .property_overrides
            .insert("speed".into(), Value::from(2));
        cfg
    }

    #[test]
    fn assigning_one_display_leaves_the_others_their_wallpaper_and_properties() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D2", "/b".into(), &connected(&["D1", "D2", "D3"]));
        assert_eq!(shown(&cfg, "D2"), Some("/b".into()));
        for other in ["D1", "D3"] {
            let kept = cfg.assignment_for_monitor(other).expect(other);
            assert_eq!(kept.wallpaper_path, PathBuf::from("/a"));
            assert_eq!(kept.property_overrides["speed"], Value::from(2));
            assert!(cfg.monitors.contains_key(other));
        }
        assert!(cfg.monitors["D2"].property_overrides.is_empty());
        assert!(!cfg.monitors.contains_key("default"));
    }

    #[test]
    fn a_monitor_plugged_in_after_the_split_shows_the_all_displays_wallpaper() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D1", "/b".into(), &connected(&["D1", "D2"]));
        assert_eq!(shown(&cfg, "D9"), Some("/a".into()));
        // Also after a restart.
        let saved = cfg.to_pretty_json().expect("serialize");
        let loaded: AppSettings = serde_json::from_str(&saved).expect("parse");
        assert_eq!(shown(&loaded, "D9"), Some("/a".into()));
    }

    #[test]
    fn assigning_all_displays_replaces_every_display() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D1", "/b".into(), &connected(&["D1", "D2"]));
        cfg.assign_wallpaper("default", "/c".into(), &connected(&["D1", "D2"]));
        assert_eq!(cfg.monitors.len(), 1);
        assert_eq!(cfg.other_monitors, None);
        assert_eq!(shown(&cfg, "D9"), Some("/c".into()));
    }

    #[test]
    fn giving_one_display_the_wallpaper_all_already_show_does_not_split() {
        let mut cfg = all_displays("/a");
        let before = cfg.clone();
        cfg.assign_wallpaper("D1", "/a".into(), &connected(&["D1", "D2"]));
        assert_eq!(cfg, before);
    }

    #[test]
    fn settings_written_before_this_field_load_unchanged() {
        let old = r#"{"monitors":{"default":{"wallpaper_path":"/a"}}}"#;
        let cfg: AppSettings = serde_json::from_str(old).expect("parse");
        assert_eq!(cfg.other_monitors, None);
        assert_eq!(shown(&cfg, "D1"), Some("/a".into()));
        assert!(
            !cfg.to_pretty_json()
                .expect("json")
                .contains("other_monitors")
        );
    }

    #[test]
    fn worker_assignments_cover_connected_monitors_without_an_entry() {
        let dir = std::env::temp_dir().join(format!("frame-assign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "").expect("a");
        std::fs::write(&b, "").expect("b");
        let mut cfg = AppSettings::default();
        cfg.set_monitor_wallpaper("default", a.clone());
        let two = connected(&["D1", "D2"]);
        assert_eq!(
            cfg.worker_assignments(&two),
            BTreeMap::from([("default".to_string(), a.clone())])
        );
        cfg.assign_wallpaper("D2", b.clone(), &two);
        let replugged = cfg.worker_assignments(&connected(&["D2", "D3"]));
        assert_eq!(replugged.get("D2"), Some(&b));
        assert_eq!(replugged.get("D3"), Some(&a));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
