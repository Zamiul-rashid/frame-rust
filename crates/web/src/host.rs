//! Per-monitor WebView2 wallpaper host powered by `wry` (`build_as_child`).

#[cfg(windows)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::{Arc, Mutex};

use frame_scene::WallpaperProject;
#[cfg(windows)]
use raw_window_handle::HasWindowHandle;
#[cfg(windows)]
use serde_json::Value;
#[cfg(windows)]
use wry::dpi::{PhysicalPosition, PhysicalSize};
#[cfg(windows)]
use wry::{
    MemoryUsageLevel, Rect, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows,
    WebViewExtWindows,
};

use crate::error::{Result, WebError};
#[cfg(windows)]
use crate::protocol::{WALLPAPER_PROTOCOL_SCHEME, build_entry_url, serve_local_asset};
#[cfg(windows)]
use crate::shim::{
    MediaPlaybackState, MediaPropertiesEvent, MediaThumbnailEvent, MediaTimelineEvent,
    build_apply_general_properties_js, build_apply_user_properties_js, build_audio_dispatch_js,
    build_directory_files_js, build_media_properties_js, build_media_thumbnail_js,
    build_preload_shim_js_with_options, build_resolve_random_file_js, build_set_paused_js,
    project_properties_to_js_map,
};

/// IPC message emitted by the Wallpaper Engine JS shim back to the Rust host.
#[derive(Debug, Clone)]
pub enum WebIpcMessage {
    /// Page finished parsing and `window.__frameBridge` is ready.
    DomReady,
    /// Wallpaper registered a Wallpaper Engine audio (`"audio"`) or media (`"media"`) listener.
    ListenerRegistered {
        /// Listener family (`"audio"` or `"media"`).
        kind: String,
    },
    /// Wallpaper called `window.wallpaperRequestRandomFileForProperty(propertyName, cb)`.
    RequestRandomFile {
        /// Internal request ID to match the JS callback.
        id: u64,
        /// Directory property key from `project.json`.
        property_name: String,
    },
}

/// Configuration for creating a [`WebWallpaperView`](crate::WebWallpaperView).
#[derive(Debug, Clone)]
pub struct WebWallpaperConfig {
    /// Root folder of the web wallpaper on disk.
    pub root_dir: PathBuf,
    /// Relative entry HTML path (e.g. `"index.html"`).
    pub entry_file: String,
    /// Initial physical viewport width.
    pub width: u32,
    /// Initial physical viewport height.
    pub height: u32,
    /// Target FPS reported via `applyGeneralProperties({ fps })`.
    pub target_fps: u32,
    /// UI language reported via `applyGeneralProperties({ language })`.
    pub language: String,
    /// Optional parsed `project.json` for initial `applyUserProperties`.
    pub project: Option<WallpaperProject>,
    /// Enable WebView2 DevTools (default `false` for lower memory/overhead).
    pub devtools: bool,
    /// Mute Chromium/WebView2 audio playback for this web wallpaper.
    pub muted: bool,
    /// Quality render resolution scale percentage (`50..=100`, default `100`).
    pub render_scale_percent: u8,
    /// Prefer high-performance discrete GPU for WebGL instead of integrated `low-power` GPU.
    pub high_perf_gpu: bool,
    /// Monitor DPI scale factor (`dpi_x / 96.0`, e.g. `1.0`, `1.25`, `1.5`, `2.0`) used to
    /// convert physical monitor pixels into Chromium CSS viewport coordinates for native CDP input.
    pub dpi_scale: f32,
}

#[cfg(windows)]
/// Hosted WebView2 child view rendering a Wallpaper Engine HTML/JS wallpaper inside a monitor HWND.
pub struct WebWallpaperView {
    // Field declaration order matters: drop `webview` before `_web_context`.
    webview: WebView,
    _web_context: WebContext,
    dpi_scale: f32,
    paused: bool,
    muted: bool,
    wants_audio: bool,
    wants_media: bool,
    needs_media_resync: bool,
    ipc_inbox: Arc<Mutex<Vec<WebIpcMessage>>>,
    directory_bindings: BTreeMap<String, PathBuf>,
    random_counter: usize,
}

#[cfg(windows)]
fn web_wallpaper_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("frame-rust").join("webview-wallpaper")
}

/// Compact WebView2 browser arguments for web wallpapers.
///
/// Must stay strictly under 520 characters (WebView2 Runtime 159+ rejects
/// `AdditionalBrowserArguments` above ~600 chars with `HRESULT(0x80070490)`), and must remain
/// 100% identical across all web wallpapers so shared `webview-wallpaper` profiles never hit
/// `HRESULT(0x8007139F)` (`ERROR_INVALID_STATE`).
#[cfg(windows)]
const WEB_WALLPAPER_BROWSER_ARGS: &str = "\
--autoplay-policy=no-user-gesture-required \
--disable-features=msWebOOUI,Translate,OptimizationHints,MediaRouter,BackForwardCache,Prerender2 \
--no-first-run \
--disable-background-networking \
--disable-sync \
--disable-extensions \
--renderer-process-limit=1 \
--js-flags=--max-old-space-size=128 \
--force-gpu-mem-available-mb=192 \
--disk-cache-size=16777216 \
--disable-background-timer-throttling \
--disable-renderer-backgrounding \
--disable-backgrounding-occluded-windows";

#[cfg(windows)]
impl WebWallpaperView {
    /// Builds and attaches a child WebView2 instance to `parent_window` (e.g. `WallpaperWindow`).
    pub fn build_for_window<W: HasWindowHandle>(
        parent_window: &W,
        config: WebWallpaperConfig,
    ) -> Result<Self> {
        let entry_disk = config.root_dir.join(&config.entry_file);
        if !entry_disk.is_file() {
            return Err(WebError::EntryNotFound(entry_disk));
        }

        let initial_user_props = config
            .project
            .as_ref()
            .map(project_properties_to_js_map)
            .unwrap_or_default();
        let initial_user_json = serde_json::to_string(&Value::Object(initial_user_props))
            .map_err(|e| WebError::Serialization(e.to_string()))?;
        let initial_general_json = serde_json::to_string(&serde_json::json!({
            "fps": config.target_fps,
            "language": config.language,
            "__frameMuted": config.muted,
        }))
        .map_err(|e| WebError::Serialization(e.to_string()))?;

        let render_scale = (f32::from(config.render_scale_percent.clamp(50, 100))) / 100.0;
        let preload_js = build_preload_shim_js_with_options(
            &initial_user_json,
            &initial_general_json,
            render_scale,
            !config.high_perf_gpu,
        );
        let root_for_protocol = config.root_dir.clone();
        let entry_url = build_entry_url(&config.entry_file);

        let ipc_inbox: Arc<Mutex<Vec<WebIpcMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let ipc_sink = Arc::clone(&ipc_inbox);

        let bounds = Rect {
            position: PhysicalPosition::new(0, 0).into(),
            size: PhysicalSize::new(config.width.max(1), config.height.max(1)).into(),
        };

        let data_dir = web_wallpaper_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);

        let browser_args = WEB_WALLPAPER_BROWSER_ARGS;

        // Retry briefly if a retiring overlap-hotswap worker is still releasing the WebView2
        // environment lock (`0x8007139F` / `ERROR_INVALID_STATE`).
        let mut last_err = String::new();
        let mut created = None;
        for attempt in 0..3u32 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(250 * u64::from(attempt)));
            }
            let mut web_context = WebContext::new(Some(data_dir.clone()));
            let root_for_protocol = root_for_protocol.clone();
            let ipc_sink = Arc::clone(&ipc_sink);
            let res = WebViewBuilder::new_with_web_context(&mut web_context)
                .with_bounds(bounds)
                .with_background_color((0, 0, 0, 255))
                .with_autoplay(true)
                .with_devtools(config.devtools)
                .with_default_context_menus(config.devtools)
                .with_browser_accelerator_keys(config.devtools)
                .with_https_scheme(true)
                .with_initialization_script(&preload_js)
                .with_additional_browser_args(browser_args)
                .with_custom_protocol(WALLPAPER_PROTOCOL_SCHEME.to_string(), move |_wv_id, req| {
                    serve_local_asset(&root_for_protocol, &req)
                })
                .with_ipc_handler(move |req| {
                    if let Ok(val) = serde_json::from_str::<Value>(req.body()) {
                        let msg_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                        let parsed = match msg_type {
                            "domReady" => Some(WebIpcMessage::DomReady),
                            "listenerRegistered" => Some(WebIpcMessage::ListenerRegistered {
                                kind: val
                                    .get("kind")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            }),
                            "requestRandomFile" => Some(WebIpcMessage::RequestRandomFile {
                                id: val.get("id").and_then(Value::as_u64).unwrap_or(0),
                                property_name: val
                                    .get("propertyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            }),
                            _ => None,
                        };
                        if let Some(m) = parsed
                            && let Ok(mut guard) = ipc_sink.lock()
                        {
                            guard.push(m);
                        }
                    }
                })
                .with_url(&entry_url)
                .build_as_child(parent_window);
            match res {
                Ok(wv) => {
                    created = Some((wv, web_context));
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    if !last_err.contains("0x8007139F") && !last_err.contains("8007139f") {
                        break;
                    }
                    tracing::warn!(
                        attempt = attempt + 1,
                        error = %last_err,
                        "transient WebView2 0x8007139F during startup; retrying"
                    );
                }
            }
        }
        let (webview, web_context) = created.ok_or(WebError::WebView(last_err))?;

        tracing::info!(
            url = %entry_url,
            width = config.width,
            height = config.height,
            "initialized WebView2 wallpaper"
        );

        Ok(Self {
            webview,
            _web_context: web_context,
            dpi_scale: config.dpi_scale.max(0.5),
            paused: false,
            muted: config.muted,
            wants_audio: false,
            wants_media: false,
            needs_media_resync: false,
            ipc_inbox,
            directory_bindings: BTreeMap::new(),
            random_counter: 0,
        })
    }

    /// Resizes the child WebView2 bounds to match physical monitor dimensions.
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        let bounds = Rect {
            position: PhysicalPosition::new(0, 0).into(),
            size: PhysicalSize::new(width.max(1), height.max(1)).into(),
        };
        self.webview
            .set_bounds(bounds)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Updates the monitor DPI scale factor after a display scaling change.
    pub fn set_dpi_scale(&mut self, dpi_scale: f32) {
        self.dpi_scale = dpi_scale.max(0.5);
    }

    /// Pauses or resumes the web wallpaper, invoking `wallpaperPropertyListener.setPaused`
    /// (which suspends `requestAnimationFrame`, `<video>` playback, and CSS animations) and
    /// lowering WebView2 memory target while keeping the last rendered frame visible behind
    /// desktop icons so maximizing/minimizing windows never flashes the bare Windows desktop.
    pub fn set_paused(&mut self, paused: bool) -> Result<()> {
        if self.paused == paused {
            return Ok(());
        }
        let js = build_set_paused_js(paused);
        let _ = self.webview.evaluate_script(&js);
        let _ = self.webview.set_memory_usage_level(if paused {
            MemoryUsageLevel::Low
        } else {
            MemoryUsageLevel::Normal
        });
        self.paused = paused;
        if !paused {
            self.needs_media_resync = true;
        }
        Ok(())
    }

    /// Returns whether this web wallpaper is currently paused.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns `true` if the web page called `window.wallpaperRegisterAudioListener`.
    #[must_use]
    pub const fn wants_audio(&self) -> bool {
        self.wants_audio
    }

    /// Returns `true` if the web page called any `window.wallpaperRegisterMedia*Listener`.
    #[must_use]
    pub const fn wants_media(&self) -> bool {
        self.wants_media
    }

    /// Returns `true` once after `DomReady`, late media listener registration, or unpausing
    /// so the host pushes the current SMTC media snapshot + timeline immediately.
    pub const fn take_media_resync_needed(&mut self) -> bool {
        let flag = self.needs_media_resync;
        self.needs_media_resync = false;
        flag
    }

    /// Mutes or unmutes `<audio>`/`<video>` and Web Audio contexts inside the web wallpaper at runtime.
    pub fn set_muted(&mut self, muted: bool) {
        if self.muted == muted {
            return;
        }
        self.muted = muted;
        let flag = if muted { "true" } else { "false" };
        let js = format!("window.__frameBridge && window.__frameBridge.setMuted({flag});");
        let _ = self.webview.evaluate_script(&js);
    }

    /// Binds a local folder to a `directory` user property (`ondemand` / `fetchall`).
    pub fn bind_directory_property(&mut self, property_name: impl Into<String>, dir: PathBuf) {
        self.directory_bindings.insert(property_name.into(), dir);
    }

    /// Drains queued IPC messages from JavaScript (handling `requestRandomFile` automatically)
    /// and returns all observed messages.
    pub fn pump_ipc(&mut self) -> Vec<WebIpcMessage> {
        let messages = {
            let Ok(mut guard) = self.ipc_inbox.lock() else {
                return Vec::new();
            };
            std::mem::take(&mut *guard)
        };

        for msg in &messages {
            match msg {
                WebIpcMessage::DomReady => {
                    self.needs_media_resync = true;
                }
                WebIpcMessage::ListenerRegistered { kind } => match kind.as_str() {
                    "audio" => self.wants_audio = true,
                    "media" => {
                        self.wants_media = true;
                        self.needs_media_resync = true;
                    }
                    _ => {}
                },
                WebIpcMessage::RequestRandomFile { id, property_name } => {
                    let picked = self.pick_random_file(property_name).unwrap_or_default();
                    if let Ok(js) = build_resolve_random_file_js(*id, property_name, &picked) {
                        let _ = self.webview.evaluate_script(&js);
                    }
                }
            }
        }
        messages
    }

    fn pick_random_file(&mut self, property_name: &str) -> Option<String> {
        let dir = self.directory_bindings.get(property_name)?;
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        if files.is_empty() {
            return None;
        }
        let idx = self.random_counter % files.len();
        self.random_counter = self.random_counter.wrapping_add(1);
        Some(files[idx].to_string_lossy().replace('\\', "/"))
    }

    /// Sends updated user properties to `window.wallpaperPropertyListener.applyUserProperties`.
    pub fn apply_user_properties(&self, props: &BTreeMap<String, Value>) -> Result<()> {
        let js = build_apply_user_properties_js(props)?;
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Sends general settings (`fps`, `language`) to `applyGeneralProperties`.
    pub fn apply_general_properties(&self, fps: u32, language: &str) -> Result<()> {
        let js = build_apply_general_properties_js(fps, language)?;
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Pushes a 128-element stereo audio spectrum (`0..63` L, `64..127` R) to registered listeners.
    pub fn push_audio_spectrum(&self, samples: &[f32; 128]) -> Result<()> {
        let js = build_audio_dispatch_js(samples);
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `wallpaperRegisterMediaStatusListener`.
    pub fn push_media_status(&self, enabled: bool) -> Result<()> {
        let js = format!(
            "window.__frameBridge && window.__frameBridge.dispatchMediaStatus({});",
            if enabled { "true" } else { "false" }
        );
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `wallpaperRegisterMediaPropertiesListener`.
    pub fn push_media_properties(&self, ev: &MediaPropertiesEvent) -> Result<()> {
        let js = build_media_properties_js(ev)?;
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `wallpaperRegisterMediaPlaybackListener`.
    pub fn push_media_playback(&self, state: MediaPlaybackState) -> Result<()> {
        let js = format!(
            "window.__frameBridge && window.__frameBridge.dispatchMediaPlayback({});",
            state as u8
        );
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `wallpaperRegisterMediaTimelineListener`.
    pub fn push_media_timeline(&self, ev: MediaTimelineEvent) -> Result<()> {
        let pos = if ev.position.is_finite() {
            ev.position.max(0.0)
        } else {
            0.0
        };
        let dur = if ev.duration.is_finite() {
            ev.duration.max(0.0)
        } else {
            0.0
        };
        let js = format!(
            "window.__frameBridge && window.__frameBridge.dispatchMediaTimeline({pos:.3}, {dur:.3});"
        );
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `wallpaperRegisterMediaThumbnailListener`.
    pub fn push_media_thumbnail(&self, ev: &MediaThumbnailEvent) -> Result<()> {
        let js = build_media_thumbnail_js(ev)?;
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Notifies `userDirectoryFilesAddedOrChanged` or `userDirectoryFilesRemoved`.
    pub fn notify_directory_files(
        &self,
        property_name: &str,
        files: &[String],
        removed: bool,
    ) -> Result<()> {
        let js = build_directory_files_js(property_name, files, removed)?;
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Dispatches a trusted browser-level mouse event via WebView2 CDP `Input.dispatchMouseEvent`.
    ///
    /// Routing through Chromium's browser-process `InputRouter` handles hit-testing, CSS `:hover`,
    /// pointer capture, and cross-origin `<iframe>` wallpapers (e.g. Elastic Man) without stealing
    /// desktop focus or violating the Same-Origin Policy.
    fn dispatch_cdp_mouse_event(
        &self,
        event_type: &str,
        local_x: i32,
        local_y: i32,
        button: &str,
        buttons: u8,
        click_count: u8,
    ) -> Result<()> {
        let params_json = format_cdp_mouse_params(
            event_type,
            local_x,
            local_y,
            self.dpi_scale,
            button,
            buttons,
            click_count,
        );
        let method_w: Vec<u16> = "Input.dispatchMouseEvent\0".encode_utf16().collect();
        let params_w: Vec<u16> = params_json
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let core = self.webview.webview();
        // SAFETY: `method_w` and `params_w` are valid NUL-terminated UTF-16 buffers for the
        // duration of `CallDevToolsProtocolMethod`; `None` is a valid optional completion handler.
        unsafe {
            core.CallDevToolsProtocolMethod(
                windows_core::PCWSTR(method_w.as_ptr()),
                windows_core::PCWSTR(params_w.as_ptr()),
                None,
            )
        }
        .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Forwards a monitor-local mouse move event (physical pixels + button bitmask) into the DOM.
    pub fn forward_mouse_move(&self, local_x: i32, local_y: i32) -> Result<()> {
        self.forward_mouse_move_with_buttons(local_x, local_y, 0)
    }

    /// Forwards a monitor-local mouse move event with active button state (`1` = primary button held).
    pub fn forward_mouse_move_with_buttons(
        &self,
        local_x: i32,
        local_y: i32,
        buttons: u8,
    ) -> Result<()> {
        let button = if buttons != 0 { "left" } else { "none" };
        if self
            .dispatch_cdp_mouse_event("mouseMoved", local_x, local_y, button, buttons, 0)
            .is_ok()
        {
            return Ok(());
        }
        let js = format!(
            "window.__frameBridge && window.__frameBridge.dispatchMouseMove({local_x}, {local_y}, {buttons});"
        );
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }

    /// Forwards a primary mouse button press or release (plus `click` on release) into the DOM.
    pub fn forward_mouse_button(&self, local_x: i32, local_y: i32, is_down: bool) -> Result<()> {
        let ev_type = if is_down {
            "mousePressed"
        } else {
            "mouseReleased"
        };
        if self
            .dispatch_cdp_mouse_event(ev_type, local_x, local_y, "left", u8::from(is_down), 1)
            .is_ok()
        {
            return Ok(());
        }
        let flag = if is_down { "true" } else { "false" };
        let js = format!(
            "window.__frameBridge && window.__frameBridge.dispatchMouseButton({local_x}, {local_y}, {flag});"
        );
        self.webview
            .evaluate_script(&js)
            .map_err(|e| WebError::WebView(e.to_string()))
    }
}

#[cfg(windows)]
fn format_cdp_mouse_params(
    event_type: &str,
    local_x: i32,
    local_y: i32,
    dpi_scale: f32,
    button: &str,
    buttons: u8,
    click_count: u8,
) -> String {
    let scale = f64::from(dpi_scale.max(0.5));
    let css_x = f64::from(local_x) / scale;
    let css_y = f64::from(local_y) / scale;
    format!(
        r#"{{"type":"{event_type}","x":{css_x:.2},"y":{css_y:.2},"button":"{button}","buttons":{buttons},"clickCount":{click_count}}}"#
    )
}

/// Resolves either a WE web wallpaper folder (with `project.json`) or a direct `.html` file
/// into `(root_dir, relative_entry, optional_project)`.
pub fn resolve_web_wallpaper_input(
    input: &Path,
) -> Result<(PathBuf, String, Option<WallpaperProject>)> {
    if input.is_dir() {
        let proj_path = input.join("project.json");
        if proj_path.is_file() {
            let project = WallpaperProject::load_from_dir(input)
                .map_err(|e| WebError::WebView(e.to_string()))?;
            let entry_abs = project
                .resolve_entry_path(input)
                .map_err(|e| WebError::WebView(e.to_string()))?;
            if !entry_abs.is_file() {
                return Err(WebError::EntryNotFound(entry_abs));
            }
            return Ok((input.to_path_buf(), project.file.clone(), Some(project)));
        }
        let default_index = input.join("index.html");
        if default_index.is_file() {
            return Ok((input.to_path_buf(), "index.html".to_string(), None));
        }
        return Err(WebError::EntryNotFound(default_index));
    }

    if input.is_file() {
        let root = input
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let file_name = input
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("index.html")
            .to_string();
        return Ok((root, file_name, None));
    }

    Err(WebError::EntryNotFound(input.to_path_buf()))
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    use super::{WEB_WALLPAPER_BROWSER_ARGS, format_cdp_mouse_params};

    #[test]
    fn web_wallpaper_browser_args_stay_under_webview2_length_limit() {
        assert!(
            WEB_WALLPAPER_BROWSER_ARGS.len() < 520,
            "WEB_WALLPAPER_BROWSER_ARGS length {} risks WebView2 0x80070490",
            WEB_WALLPAPER_BROWSER_ARGS.len()
        );
    }

    #[test]
    fn cdp_mouse_params_scale_physical_pixels_to_css_coordinates() {
        let json = format_cdp_mouse_params("mousePressed", 1500, 750, 1.5, "left", 1, 1);
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(parsed["type"], "mousePressed");
        assert_eq!(parsed["x"].as_f64(), Some(1000.0));
        assert_eq!(parsed["y"].as_f64(), Some(500.0));
        assert_eq!(parsed["button"], "left");
        assert_eq!(parsed["buttons"], 1);
        assert_eq!(parsed["clickCount"], 1);
    }
}
