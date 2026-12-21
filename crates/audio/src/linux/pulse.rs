//! Minimal runtime binding to the PulseAudio asynchronous client API (`libpulse.so.0`), which
//! is served by both PulseAudio and `pipewire-pulse`.
//!
//! Only the standard `pa_mainloop` is used, iterated without blocking from the owning thread, so
//! a hung server can never stall a shutdown. Struct layouts follow the public headers
//! `pulse/introspect.h`, `pulse/sample.h`, `pulse/channelmap.h` and `pulse/volume.h`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use libloading::Library;

use super::Signal;

/// `PA_CONTEXT_NOAUTOSPAWN`: never start a sound server.
const CONTEXT_NOAUTOSPAWN: c_int = 1;
const CONTEXT_READY: c_int = 4;
const CONTEXT_FAILED: c_int = 5;
const STREAM_READY: c_int = 2;
const STREAM_FAILED: c_int = 3;
const OPERATION_RUNNING: c_int = 0;
/// `PA_SAMPLE_FLOAT32LE`.
const SAMPLE_FLOAT32LE: c_int = 5;
/// `PA_STREAM_DONT_MOVE`.
pub(super) const STREAM_DONT_MOVE: c_int = 0x0200;
/// `PA_STREAM_PEAK_DETECT`.
pub(super) const STREAM_PEAK_DETECT: c_int = 0x0800;
/// `PA_STREAM_ADJUST_LATENCY`.
pub(super) const STREAM_ADJUST_LATENCY: c_int = 0x2000;
/// `PA_STREAM_DONT_INHIBIT_AUTO_SUSPEND`: listening must not keep an idle sound card awake.
pub(super) const STREAM_DONT_INHIBIT_AUTO_SUSPEND: c_int = 0x8000;
/// Upper bound on connecting and on one introspection request.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// Poll step while waiting for a reply.
const REPLY_STEP: Duration = Duration::from_millis(2);

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct ChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
struct CVolume {
    channels: u8,
    values: [u32; 32],
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

/// Leading fields of `pa_server_info`.
#[repr(C)]
struct ServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: SampleSpec,
    default_sink_name: *const c_char,
}

/// Leading fields of `pa_sink_info`.
#[repr(C)]
struct SinkInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    owner_module: u32,
    volume: CVolume,
    mute: c_int,
    monitor_source: u32,
    monitor_source_name: *const c_char,
}

/// Leading fields of `pa_sink_input_info`, up to `has_volume`.
#[repr(C)]
struct SinkInputInfo {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    sink: u32,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    volume: CVolume,
    buffer_usec: u64,
    sink_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    mute: c_int,
    proplist: *const c_void,
    corked: c_int,
    has_volume: c_int,
}

/// Leading fields of `pa_client_info`.
#[repr(C)]
struct ClientInfo {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    driver: *const c_char,
    proplist: *const c_void,
}

/// Who a stream or client says it is, and who the server saw connect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Identity {
    /// `application.process.id`, set by the client itself (a namespaced pid in a sandbox).
    pub pid: Option<u32>,
    /// `pipewire.sec.pid`, set by the server from the socket credentials. For clients of the
    /// PulseAudio protocol this is the `pipewire-pulse` server itself.
    pub peer_pid: Option<u32>,
    /// `application.name`.
    pub app_name: String,
    /// `pipewire.access.portal.app_id`, set for sandboxed clients.
    pub portal_app_id: String,
    /// `pipewire.access` is `flatpak`.
    pub sandboxed: bool,
}

/// One playback stream as reported by the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SinkInput {
    pub index: u32,
    pub sink: u32,
    pub corked: bool,
    pub muted: bool,
    /// The stream volume is exactly zero on every channel.
    pub zero_volume: bool,
    /// Index of the client that owns the stream (see [`Connection::clients`]).
    pub client: u32,
    /// Identity properties of the stream itself. Native PipeWire streams carry few of them;
    /// the rest are on the owning client.
    pub identity: Identity,
    /// `media.role`.
    pub role: String,
}

macro_rules! pulse_api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// Resolved `libpulse` entry points.
        struct Api {
            _lib: Library,
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn from_library(lib: Library) -> Result<Self, String> {
                // SAFETY: each signature matches the declaration in the public `pulse/*.h`
                // headers, and the pointers stay valid because `_lib` lives as long as `Api`.
                unsafe {
                    $(let $name = *lib
                        .get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(
                            concat!("pa_", stringify!($name), "\0").as_bytes(),
                        )
                        .map_err(|e| e.to_string())?;)*
                    Ok(Self { _lib: lib, $($name,)* })
                }
            }
        }
    };
}

pulse_api! {
    mainloop_new: fn() -> *mut c_void;
    mainloop_free: fn(*mut c_void);
    mainloop_get_api: fn(*mut c_void) -> *const c_void;
    mainloop_iterate: fn(*mut c_void, c_int, *mut c_int) -> c_int;
    proplist_new: fn() -> *mut c_void;
    proplist_free: fn(*mut c_void);
    proplist_sets: fn(*mut c_void, *const c_char, *const c_char) -> c_int;
    proplist_gets: fn(*const c_void, *const c_char) -> *const c_char;
    context_new_with_proplist: fn(*const c_void, *const c_char, *const c_void) -> *mut c_void;
    context_connect: fn(*mut c_void, *const c_char, c_int, *const c_void) -> c_int;
    context_get_state: fn(*mut c_void) -> c_int;
    context_disconnect: fn(*mut c_void);
    context_unref: fn(*mut c_void);
    context_get_server_info: fn(*mut c_void, ServerCb, *mut c_void) -> *mut c_void;
    context_get_sink_info_by_name: fn(*mut c_void, *const c_char, SinkCb, *mut c_void) -> *mut c_void;
    context_get_sink_info_by_index: fn(*mut c_void, u32, SinkCb, *mut c_void) -> *mut c_void;
    context_get_sink_input_info_list: fn(*mut c_void, SinkInputCb, *mut c_void) -> *mut c_void;
    context_get_client_info_list: fn(*mut c_void, ClientCb, *mut c_void) -> *mut c_void;
    operation_get_state: fn(*mut c_void) -> c_int;
    operation_cancel: fn(*mut c_void);
    operation_unref: fn(*mut c_void);
    stream_new: fn(*mut c_void, *const c_char, *const SampleSpec, *const ChannelMap) -> *mut c_void;
    stream_set_monitor_stream: fn(*mut c_void, u32) -> c_int;
    stream_connect_record: fn(*mut c_void, *const c_char, *const BufferAttr, c_int) -> c_int;
    stream_get_state: fn(*mut c_void) -> c_int;
    stream_readable_size: fn(*mut c_void) -> usize;
    stream_peek: fn(*mut c_void, *mut *const c_void, *mut usize) -> c_int;
    stream_drop: fn(*mut c_void) -> c_int;
    stream_disconnect: fn(*mut c_void) -> c_int;
    stream_unref: fn(*mut c_void);
}

type ServerCb = unsafe extern "C" fn(*mut c_void, *const ServerInfo, *mut c_void);
type SinkCb = unsafe extern "C" fn(*mut c_void, *const SinkInfo, c_int, *mut c_void);
type ClientCb = unsafe extern "C" fn(*mut c_void, *const ClientInfo, c_int, *mut c_void);
type SinkInputCb = unsafe extern "C" fn(*mut c_void, *const SinkInputInfo, c_int, *mut c_void);

/// Loads `libpulse.so.0` once per process; a missing library is logged once.
fn api() -> Option<Arc<Api>> {
    static API: OnceLock<Option<Arc<Api>>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: loading the system `libpulse` runs only its standard initializers.
        let loaded = unsafe { Library::new("libpulse.so.0") }
            .map_err(|e| e.to_string())
            .and_then(Api::from_library);
        match loaded {
            Ok(api) => Some(Arc::new(api)),
            Err(error) => {
                tracing::warn!(%error, "libpulse is unavailable; system audio features are off");
                None
            }
        }
    })
    .clone()
}

/// Returns `true` when `libpulse` could be loaded.
pub(super) fn available() -> bool {
    api().is_some()
}

fn owned(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null strings handed out by libpulse are NUL-terminated and valid for the
    // duration of the callback that received them.
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

unsafe extern "C" fn server_cb(_c: *mut c_void, info: *const ServerInfo, data: *mut c_void) {
    // SAFETY: `data` is the `Option<String>` passed to `context_get_server_info`, alive until
    // the operation is finished or cancelled; `info` is null or valid for this call.
    unsafe {
        if let Some(info) = info.as_ref() {
            *data.cast::<Option<String>>() = owned(info.default_sink_name);
        }
    }
}

unsafe extern "C" fn sink_cb(
    _c: *mut c_void,
    info: *const SinkInfo,
    eol: c_int,
    data: *mut c_void,
) {
    if eol != 0 {
        return;
    }
    // SAFETY: as in `server_cb`, with `data` pointing to an `Option<String>`.
    unsafe {
        if let Some(info) = info.as_ref() {
            *data.cast::<Option<String>>() = owned(info.monitor_source_name);
        }
    }
}

/// Context for [`sink_input_cb`].
struct SinkInputList<'a> {
    api: &'a Api,
    items: Vec<SinkInput>,
}

unsafe extern "C" fn sink_input_cb(
    _c: *mut c_void,
    info: *const SinkInputInfo,
    eol: c_int,
    data: *mut c_void,
) {
    if eol != 0 {
        return;
    }
    // SAFETY: `data` is the `SinkInputList` passed to `context_get_sink_input_info_list`, alive
    // until the operation is finished or cancelled; `info` is null or valid for this call.
    let (Some(list), Some(info)) = (
        unsafe { data.cast::<SinkInputList<'_>>().as_mut() },
        unsafe { info.as_ref() },
    ) else {
        return;
    };
    // SAFETY: `info.proplist` is the valid property list of this sink input.
    let prop = |key: &CStr| owned(unsafe { (list.api.proplist_gets)(info.proplist, key.as_ptr()) });
    let channels = usize::from(info.volume.channels).min(32);
    list.items.push(SinkInput {
        index: info.index,
        sink: info.sink,
        corked: info.corked != 0,
        muted: info.mute != 0,
        zero_volume: info.has_volume != 0 && info.volume.values[..channels].iter().all(|v| *v == 0),
        client: info.client,
        identity: identity(prop),
        role: prop(c"media.role").unwrap_or_default(),
    });
}

/// Reads an [`Identity`] out of a property list through `prop`.
fn identity(prop: impl Fn(&CStr) -> Option<String>) -> Identity {
    Identity {
        pid: prop(c"application.process.id").and_then(|v| v.parse().ok()),
        peer_pid: prop(c"pipewire.sec.pid").and_then(|v| v.parse().ok()),
        app_name: prop(c"application.name").unwrap_or_default(),
        portal_app_id: prop(c"pipewire.access.portal.app_id").unwrap_or_default(),
        sandboxed: prop(c"pipewire.access").is_some_and(|v| v == "flatpak"),
    }
}

/// Context for [`client_cb`].
struct ClientList<'a> {
    api: &'a Api,
    items: HashMap<u32, Identity>,
}

unsafe extern "C" fn client_cb(
    _c: *mut c_void,
    info: *const ClientInfo,
    eol: c_int,
    data: *mut c_void,
) {
    if eol != 0 {
        return;
    }
    // SAFETY: `data` is the `ClientList` passed to `context_get_client_info_list`, alive until
    // the operation is finished or cancelled; `info` is null or valid for this call.
    let (Some(list), Some(info)) = (unsafe { data.cast::<ClientList<'_>>().as_mut() }, unsafe {
        info.as_ref()
    }) else {
        return;
    };
    // SAFETY: `info.proplist` is the valid property list of this client.
    let prop = |key: &CStr| owned(unsafe { (list.api.proplist_gets)(info.proplist, key.as_ptr()) });
    list.items.insert(info.index, identity(prop));
}

/// Parameters of a `float32le` record stream.
#[derive(Debug, Clone, Copy)]
pub(super) struct RecordSpec {
    pub rate: u32,
    pub channels: u8,
    /// Bytes per delivered fragment; bounds the latency.
    pub fragment_bytes: u32,
    /// Record only this playback stream.
    pub sink_input: Option<u32>,
    /// `pa_stream_flags_t`.
    pub flags: c_int,
}

/// A connected PulseAudio context with its private mainloop. Not `Send`: it lives on one thread.
pub(super) struct Connection {
    api: Arc<Api>,
    mainloop: *mut c_void,
    context: *mut c_void,
}

impl Connection {
    /// Connects to the server named by `PULSE_SERVER` / `XDG_RUNTIME_DIR` as client
    /// "frame-rust", without ever spawning one.
    pub(super) fn open(signal: &Signal) -> Result<Self, String> {
        let api = api().ok_or("libpulse is unavailable")?;
        // SAFETY: creating a mainloop has no preconditions.
        let mainloop = unsafe { (api.mainloop_new)() };
        if mainloop.is_null() {
            return Err("pa_mainloop_new failed".into());
        }
        let mut conn = Self {
            api,
            mainloop,
            context: std::ptr::null_mut(),
        };
        // SAFETY: the property list is created, filled with NUL-terminated strings, copied by
        // `context_new_with_proplist` and then freed; `mainloop` outlives the context.
        unsafe {
            let props = (conn.api.proplist_new)();
            if props.is_null() {
                return Err("pa_proplist_new failed".into());
            }
            for (key, value) in [
                (c"application.name", c"frame-rust"),
                (c"application.id", c"frame-rust"),
                (c"application.icon_name", c"frame-rust"),
            ] {
                (conn.api.proplist_sets)(props, key.as_ptr(), value.as_ptr());
            }
            conn.context = (conn.api.context_new_with_proplist)(
                (conn.api.mainloop_get_api)(conn.mainloop),
                c"frame-rust".as_ptr(),
                props,
            );
            (conn.api.proplist_free)(props);
        }
        if conn.context.is_null() {
            return Err("pa_context_new failed".into());
        }
        // SAFETY: `context` is a live unconnected context; null selects the default server.
        let rc = unsafe {
            (conn.api.context_connect)(
                conn.context,
                std::ptr::null(),
                CONTEXT_NOAUTOSPAWN,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            return Err("no PulseAudio server".into());
        }
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            conn.iterate()?;
            // SAFETY: `context` is live.
            match unsafe { (conn.api.context_get_state)(conn.context) } {
                CONTEXT_READY => return Ok(conn),
                state if state >= CONTEXT_FAILED => return Err("no PulseAudio server".into()),
                _ => {}
            }
            if signal.stopped() || Instant::now() > deadline {
                return Err("connecting to the PulseAudio server timed out".into());
            }
            signal.wait(REPLY_STEP);
        }
    }

    /// Dispatches every pending event without blocking and fails once the server is gone.
    pub(super) fn iterate(&self) -> Result<(), String> {
        for _ in 0..256 {
            // SAFETY: `mainloop` is live and owned by this thread; `block = 0` never waits.
            let n = unsafe { (self.api.mainloop_iterate)(self.mainloop, 0, std::ptr::null_mut()) };
            if n < 0 {
                return Err("PulseAudio mainloop failed".into());
            }
            if n == 0 {
                break;
            }
        }
        // SAFETY: `context` is live.
        if unsafe { (self.api.context_get_state)(self.context) } >= CONTEXT_FAILED {
            return Err("PulseAudio server connection lost".into());
        }
        Ok(())
    }

    /// Drives the mainloop until `op` finishes, then releases it.
    fn finish(&self, op: *mut c_void, signal: &Signal) -> Result<(), String> {
        if op.is_null() {
            return Err("PulseAudio request failed".into());
        }
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let result = loop {
            // SAFETY: `op` is a live operation reference owned by this function.
            if unsafe { (self.api.operation_get_state)(op) } != OPERATION_RUNNING {
                break Ok(());
            }
            if let Err(e) = self.iterate() {
                break Err(e);
            }
            if signal.stopped() || Instant::now() > deadline {
                break Err("PulseAudio request timed out".into());
            }
            signal.wait(REPLY_STEP);
        };
        // SAFETY: cancelling before the unref guarantees the callback, whose user data is on the
        // caller's stack, can no longer run.
        unsafe {
            if result.is_err() {
                (self.api.operation_cancel)(op);
            }
            (self.api.operation_unref)(op);
        }
        result
    }

    /// Returns the name of the default sink, if the server has one.
    pub(super) fn default_sink(&self, signal: &Signal) -> Result<Option<String>, String> {
        let mut out: Option<String> = None;
        // SAFETY: `out` outlives the operation, which `finish` completes or cancels.
        let op = unsafe {
            (self.api.context_get_server_info)(
                self.context,
                server_cb,
                std::ptr::from_mut(&mut out).cast(),
            )
        };
        self.finish(op, signal)?;
        Ok(out)
    }

    /// Returns the monitor source name of the sink called `sink`.
    pub(super) fn monitor_of(&self, sink: &str, signal: &Signal) -> Result<Option<String>, String> {
        let name = CString::new(sink).map_err(|e| e.to_string())?;
        let mut out: Option<String> = None;
        // SAFETY: `name` and `out` outlive the operation, which `finish` completes or cancels.
        let op = unsafe {
            (self.api.context_get_sink_info_by_name)(
                self.context,
                name.as_ptr(),
                sink_cb,
                std::ptr::from_mut(&mut out).cast(),
            )
        };
        self.finish(op, signal)?;
        Ok(out)
    }

    /// Returns the monitor source name of the sink with index `sink`.
    pub(super) fn monitor_of_index(
        &self,
        sink: u32,
        signal: &Signal,
    ) -> Result<Option<String>, String> {
        let mut out: Option<String> = None;
        // SAFETY: `out` outlives the operation, which `finish` completes or cancels.
        let op = unsafe {
            (self.api.context_get_sink_info_by_index)(
                self.context,
                sink,
                sink_cb,
                std::ptr::from_mut(&mut out).cast(),
            )
        };
        self.finish(op, signal)?;
        Ok(out)
    }

    /// Lists all playback streams.
    pub(super) fn sink_inputs(&self, signal: &Signal) -> Result<Vec<SinkInput>, String> {
        let mut list = SinkInputList {
            api: &self.api,
            items: Vec::new(),
        };
        // SAFETY: `list` outlives the operation, which `finish` completes or cancels.
        let op = unsafe {
            (self.api.context_get_sink_input_info_list)(
                self.context,
                sink_input_cb,
                std::ptr::from_mut(&mut list).cast(),
            )
        };
        self.finish(op, signal)?;
        Ok(list.items)
    }

    /// Returns the identity of every client, keyed by client index.
    pub(super) fn clients(&self, signal: &Signal) -> Result<HashMap<u32, Identity>, String> {
        let mut list = ClientList {
            api: &self.api,
            items: HashMap::new(),
        };
        // SAFETY: `list` outlives the operation, which `finish` completes or cancels.
        let op = unsafe {
            (self.api.context_get_client_info_list)(
                self.context,
                client_cb,
                std::ptr::from_mut(&mut list).cast(),
            )
        };
        self.finish(op, signal)?;
        Ok(list.items)
    }

    /// Opens a record stream on `source` as described by `params`.
    pub(super) fn record(
        &self,
        name: &CStr,
        source: &str,
        params: RecordSpec,
    ) -> Result<RecordStream<'_>, String> {
        let source = CString::new(source).map_err(|e| e.to_string())?;
        let spec = SampleSpec {
            format: SAMPLE_FLOAT32LE,
            rate: params.rate,
            channels: params.channels,
        };
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: params.fragment_bytes,
        };
        // SAFETY: `context` is ready, `name` and `spec` are valid; a null map selects defaults.
        let raw =
            unsafe { (self.api.stream_new)(self.context, name.as_ptr(), &spec, std::ptr::null()) };
        if raw.is_null() {
            return Err("pa_stream_new failed".into());
        }
        let stream = RecordStream { conn: self, raw };
        // SAFETY: `raw` is an unconnected stream; `source` and `attr` are copied by the call.
        unsafe {
            if let Some(index) = params.sink_input
                && (self.api.stream_set_monitor_stream)(raw, index) < 0
            {
                return Err("pa_stream_set_monitor_stream failed".into());
            }
            if (self.api.stream_connect_record)(raw, source.as_ptr(), &attr, params.flags) < 0 {
                return Err("pa_stream_connect_record failed".into());
            }
        }
        Ok(stream)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the context (if created) is released before the mainloop it was built on, and
        // every `RecordStream` borrows `self`, so none is still alive.
        unsafe {
            if !self.context.is_null() {
                (self.api.context_disconnect)(self.context);
                (self.api.context_unref)(self.context);
            }
            (self.api.mainloop_free)(self.mainloop);
        }
    }
}

/// A record stream, disconnected on drop.
pub(super) struct RecordStream<'a> {
    conn: &'a Connection,
    raw: *mut c_void,
}

impl RecordStream<'_> {
    /// Appends all buffered samples to `out`; returns `false` while the stream is not ready yet.
    pub(super) fn read(&self, out: &mut Vec<f32>) -> Result<bool, String> {
        let api = &self.conn.api;
        // SAFETY: `raw` is a live stream of this thread's context.
        match unsafe { (api.stream_get_state)(self.raw) } {
            STREAM_READY => {}
            state if state >= STREAM_FAILED => return Err("PulseAudio record stream ended".into()),
            _ => return Ok(false),
        }
        loop {
            // SAFETY: `raw` is a ready record stream.
            let readable = unsafe { (api.stream_readable_size)(self.raw) };
            if readable == 0 || readable == usize::MAX {
                return Ok(true);
            }
            let mut data: *const c_void = std::ptr::null();
            let mut len = 0usize;
            // SAFETY: both output pointers are valid stack slots.
            if unsafe { (api.stream_peek)(self.raw, &mut data, &mut len) } < 0 {
                return Err("pa_stream_peek failed".into());
            }
            if len == 0 {
                return Ok(true);
            }
            if data.is_null() {
                // A hole in the stream is silence.
                out.extend(std::iter::repeat_n(0.0, len / 4));
            } else {
                // SAFETY: `data` holds `len` readable bytes until `stream_drop`.
                let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
                out.extend(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b)),
                );
            }
            // SAFETY: releases the fragment returned by the successful `stream_peek` above.
            unsafe { (api.stream_drop)(self.raw) };
        }
    }
}

impl Drop for RecordStream<'_> {
    fn drop(&mut self) {
        // SAFETY: `raw` is exclusively owned by this wrapper.
        unsafe {
            (self.conn.api.stream_disconnect)(self.raw);
            (self.conn.api.stream_unref)(self.raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_layouts_match_the_pulse_headers() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<SampleSpec>(), 12);
        assert_eq!(size_of::<ChannelMap>(), 132);
        assert_eq!(size_of::<CVolume>(), 132);
        assert_eq!(size_of::<BufferAttr>(), 20);
        assert_eq!(offset_of!(ServerInfo, default_sink_name), 48);
        assert_eq!(offset_of!(SinkInfo, monitor_source_name), 312);
        assert_eq!(offset_of!(SinkInputInfo, volume), 172);
        assert_eq!(offset_of!(SinkInputInfo, proplist), 344);
        assert_eq!(offset_of!(ClientInfo, proplist), 32);
    }
}
