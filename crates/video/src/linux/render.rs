//! The libmpv render-API thread of a Linux video player.
//!
//! One thread per player owns the EGL context (design V2): it waits on a condvar that mpv's update
//! callback signals, calls `mpv_render_context_update` / `mpv_render_context_render` into the
//! default framebuffer, then `eglSwapBuffers`. All EGL and render-context calls happen on that
//! thread; the update callback only sets a flag and notifies. Shutdown order: stop flag, wake,
//! join, then the caller destroys the mpv core (after the render context was freed here).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::egl::{EglWindow, SwapError};
use crate::error::{Result, VideoError};
use crate::mpv_ffi::{
    MPV_RENDER_UPDATE_FRAME, MpvLibrary, MpvOpenglFbo, MpvOpenglInitParams, MpvRenderParam,
    RENDER_API_TYPE_OPENGL, RawMpvHandle, RawRenderContext, RenderApi, render_param,
};

/// After this long without the render thread stopping, a warning is logged (the wait continues).
const SHUTDOWN_WARN_AFTER: Duration = Duration::from_secs(3);

/// How long [`RenderThread::start`] waits for EGL and the render context to come up.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// `MPV_RENDER_FRAME_INFO_PRESENT`: a video frame is queued for the next render.
const FRAME_INFO_PRESENT: u64 = 1;

/// `struct mpv_render_frame_info` from `render.h`.
#[repr(C)]
#[derive(Debug, Default)]
struct RenderFrameInfo {
    flags: u64,
    target_time: i64,
}

/// Pending work for the render thread, protected by [`RenderShared`]'s mutex.
#[derive(Debug, Default)]
struct RenderSignal {
    /// mpv reported that `mpv_render_context_update` should be called.
    dirty: bool,
    /// The player is shutting down.
    stop: bool,
    /// A new `(width, height)` for the native window.
    resize: Option<(u32, u32)>,
}

/// What the render thread should do after waking up.
#[derive(Debug, PartialEq, Eq)]
struct Wake {
    stop: bool,
    resize: Option<(u32, u32)>,
    update: bool,
}

impl RenderSignal {
    /// Takes the pending work (clearing `dirty` and `resize`; `stop` stays set), or `None`.
    fn take(&mut self) -> Option<Wake> {
        if !(self.dirty || self.stop || self.resize.is_some()) {
            return None;
        }
        Some(Wake {
            stop: self.stop,
            resize: self.resize.take(),
            update: std::mem::take(&mut self.dirty),
        })
    }
}

/// Signalling state shared by the player, the render thread and mpv's update callback.
struct RenderShared {
    signal: Mutex<RenderSignal>,
    wake: Condvar,
    /// Set after the first successful buffer swap of a video frame.
    presented: AtomicBool,
}

impl RenderShared {
    fn lock(&self) -> MutexGuard<'_, RenderSignal> {
        self.signal.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, edit: impl FnOnce(&mut RenderSignal)) {
        edit(&mut self.lock());
        self.wake.notify_one();
    }

    /// Blocks until there is work.
    fn wait(&self) -> Wake {
        let mut guard = self.lock();
        loop {
            if let Some(wake) = guard.take() {
                return wake;
            }
            guard = self
                .wake
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// mpv's update callback: only signals the render thread (calling mpv here is forbidden).
unsafe extern "C" fn on_mpv_update(ctx: *mut c_void) {
    // SAFETY: `ctx` is `Arc::as_ptr` of a `RenderShared` that outlives the render context; the
    // callback is cleared before the context is freed.
    let shared = unsafe { &*(ctx as *const RenderShared) };
    shared.post(|signal| signal.dirty = true);
}

/// `mpv_opengl_init_params::get_proc_address`: resolves GL symbols through EGL.
unsafe extern "C" fn get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: `ctx` is the `EglWindow` the render context was created with; it outlives the
    // render context. `name` is a NUL-terminated string from mpv.
    let (egl, name) = unsafe { (&*(ctx as *const EglWindow), CStr::from_ptr(name)) };
    name.to_str()
        .map_or(std::ptr::null_mut(), |name| egl.proc_address(name))
}

/// A created `mpv_render_context`; freed on drop (with the GL context current).
struct RenderContext {
    api: RenderApi,
    raw: *mut RawRenderContext,
}

impl RenderContext {
    /// Creates the render context for the initialized mpv core `mpv`.
    ///
    /// # Safety
    ///
    /// `mpv` must be a live, initialized handle; `egl` must be current on this thread and must
    /// outlive the returned context; `wl_display` must be the connection's `wl_display*`.
    unsafe fn create(
        lib: &MpvLibrary,
        mpv: *mut RawMpvHandle,
        egl: &EglWindow,
        wl_display: *mut c_void,
    ) -> Result<Self> {
        let api = *lib
            .render_api()
            .ok_or(VideoError::Unsupported("libmpv render API"))?;
        let mut init = MpvOpenglInitParams {
            get_proc_address,
            get_proc_address_ctx: std::ptr::from_ref(egl).cast_mut().cast(),
        };
        let mut params = [
            MpvRenderParam {
                kind: render_param::API_TYPE,
                data: RENDER_API_TYPE_OPENGL.as_ptr().cast_mut().cast(),
            },
            MpvRenderParam {
                kind: render_param::OPENGL_INIT_PARAMS,
                data: std::ptr::from_mut(&mut init).cast(),
            },
            MpvRenderParam {
                kind: render_param::WL_DISPLAY,
                data: wl_display,
            },
            MpvRenderParam {
                kind: render_param::INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let mut raw = std::ptr::null_mut();
        // SAFETY: `params` is an INVALID-terminated array whose payloads outlive the call.
        let code = unsafe { (api.create)(&mut raw, mpv, params.as_mut_ptr()) };
        if code < 0 || raw.is_null() {
            return Err(VideoError::Render(format!(
                "mpv_render_context_create failed (code {code}): {}",
                lib.error_string(code)
            )));
        }
        Ok(Self { api, raw })
    }

    /// Registers [`on_mpv_update`] with `shared` as its context.
    fn set_update_callback(&self, shared: &Arc<RenderShared>) {
        // SAFETY: The callback only touches `RenderShared`, which the caller keeps alive until
        // the callback is cleared in `drop`.
        unsafe {
            (self.api.set_update_callback)(
                self.raw,
                Some(on_mpv_update),
                Arc::as_ptr(shared).cast_mut().cast(),
            );
        }
    }

    /// Returns the `mpv_render_update_flag` bits.
    fn update(&self) -> u64 {
        // SAFETY: `raw` is a live render context used from its owning thread.
        unsafe { (self.api.update)(self.raw) }
    }

    /// Returns `true` when the next render draws a video frame rather than a blank surface.
    fn has_video_frame(&self) -> bool {
        let mut info = RenderFrameInfo::default();
        let param = MpvRenderParam {
            kind: render_param::NEXT_FRAME_INFO,
            data: std::ptr::from_mut(&mut info).cast(),
        };
        // SAFETY: `raw` is a live render context used from its owning thread, and `data` points
        // to a `mpv_render_frame_info` that outlives the call.
        let code = unsafe { (self.api.get_info)(self.raw, param) };
        code >= 0 && info.flags & FRAME_INFO_PRESENT != 0
    }

    /// Renders the current frame into the default framebuffer of size `(width, height)`.
    fn render(&self, width: u32, height: u32) -> Result<()> {
        let mut fbo = MpvOpenglFbo {
            fbo: 0,
            w: width as c_int,
            h: height as c_int,
            internal_format: 0,
        };
        let mut flip_y: c_int = 1;
        let mut params = [
            MpvRenderParam {
                kind: render_param::OPENGL_FBO,
                data: std::ptr::from_mut(&mut fbo).cast(),
            },
            MpvRenderParam {
                kind: render_param::FLIP_Y,
                data: std::ptr::from_mut(&mut flip_y).cast(),
            },
            MpvRenderParam {
                kind: render_param::INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: `params` is an INVALID-terminated array with payloads alive for the call; the
        // GL context is current on this thread.
        let code = unsafe { (self.api.render)(self.raw, params.as_mut_ptr()) };
        if code < 0 {
            return Err(VideoError::Render(format!(
                "mpv_render_context_render failed (code {code})"
            )));
        }
        Ok(())
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: Clearing the callback first guarantees no further signalling; `free` runs on the
        // owning thread with the GL context still current (the caller drops `EglWindow` after).
        unsafe {
            (self.api.set_update_callback)(self.raw, None, std::ptr::null_mut());
            (self.api.free)(self.raw);
        }
    }
}

/// Raw pointers handed to the render thread; all of them outlive it (see [`RenderThread::start`]).
struct ThreadInput {
    lib: Arc<MpvLibrary>,
    mpv: usize,
    wl_display: usize,
    wl_surface: usize,
    width: u32,
    height: u32,
    prepare: Prepare,
}

/// Run with the DRM render node of the GL context (when EGL tells it) before the mpv render
/// context is created, which is when libmpv loads its hardware decoder interops.
pub(crate) type Prepare = Box<dyn FnOnce(Option<PathBuf>) + Send>;

/// Handle to a running render thread.
pub(crate) struct RenderThread {
    /// Reopens the audio output after a sound server restart; dropped (joined) with the thread,
    /// hence before the mpv core.
    pub(crate) audio_watch: Option<super::ao_watch::Watch>,
    /// Reports a video that ends up decoded on the CPU; joined like `audio_watch`.
    pub(crate) decoder_watch: Option<super::ao_watch::Watch>,
    shared: Arc<RenderShared>,
    worker: Option<JoinHandle<()>>,
}

impl RenderThread {
    /// Starts the thread and waits until EGL and the mpv render context are up.
    ///
    /// # Safety
    ///
    /// `mpv` must be an initialized `mpv_handle*` that stays alive until the returned value has
    /// been dropped (dropping joins the thread, so it never outlives that drop); `wl_display` /
    /// `wl_surface` must be valid pointers of one Wayland connection that stay valid until then.
    pub(crate) unsafe fn start(
        lib: &Arc<MpvLibrary>,
        mpv: *mut RawMpvHandle,
        wl_display: *mut c_void,
        wl_surface: *mut c_void,
        width: u32,
        height: u32,
        prepare: Prepare,
    ) -> Result<Self> {
        let shared = Arc::new(RenderShared {
            signal: Mutex::new(RenderSignal::default()),
            wake: Condvar::new(),
            presented: AtomicBool::new(false),
        });
        let input = ThreadInput {
            lib: Arc::clone(lib),
            mpv: mpv as usize,
            wl_display: wl_display as usize,
            wl_surface: wl_surface as usize,
            width,
            height,
            prepare,
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("frame-video-render".to_owned())
            .spawn(move || render_main(input, thread_shared, ready_tx))
            .map_err(|err| VideoError::Render(format!("cannot spawn the render thread: {err}")))?;
        // From here on, dropping `this` (also on the error paths below) stops and joins the thread
        // before the caller can destroy the mpv core or the window.
        let this = Self {
            audio_watch: None,
            decoder_watch: None,
            shared,
            worker: Some(worker),
        };
        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(this),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(VideoError::Render(
                "the render thread did not start in time".into(),
            )),
        }
    }

    /// Returns `true` once a video frame has been handed to the compositor.
    pub(crate) fn first_frame_presented(&self) -> bool {
        self.shared.presented.load(Ordering::Acquire)
    }

    /// Asks the thread to resize the native window to `width` x `height` pixels.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        self.shared
            .post(|signal| signal.resize = Some((width, height)));
    }

    /// Stops the thread and waits for it to finish (render context freed, EGL torn down).
    ///
    /// The wait is unbounded on purpose: a thread that outlived this call could still touch the
    /// window's surface or the mpv core after the caller destroyed them. A warning is logged
    /// when the thread takes longer than [`SHUTDOWN_WARN_AFTER`] (for example a hung driver).
    /// Idempotent.
    fn stop_and_join(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        self.shared.post(|signal| signal.stop = true);
        let started = Instant::now();
        let mut warned = false;
        while !worker.is_finished() {
            if !warned && started.elapsed() >= SHUTDOWN_WARN_AFTER {
                warned = true;
                tracing::warn!("the video render thread is slow to stop; still waiting");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if worker.join().is_err() {
            tracing::warn!("the video render thread panicked");
        }
    }
}

impl Drop for RenderThread {
    /// Stops and joins the render thread (see [`Self::stop_and_join`]).
    fn drop(&mut self) {
        // While frames are still being consumed, so that the core can answer it.
        self.audio_watch = None;
        self.decoder_watch = None;
        self.stop_and_join();
    }
}

/// Body of the render thread.
fn render_main(input: ThreadInput, shared: Arc<RenderShared>, ready: mpsc::Sender<Result<()>>) {
    let wl_display = input.wl_display as *mut c_void;
    // SAFETY: `RenderThread::start` documents that the display and surface pointers stay valid
    // until the thread has finished.
    let egl = match unsafe {
        EglWindow::create(
            wl_display,
            input.wl_surface as *mut c_void,
            input.width,
            input.height,
        )
    } {
        Ok(egl) => Box::new(egl),
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    if let Err(err) = egl.make_current() {
        let _ = ready.send(Err(err));
        return;
    }
    (input.prepare)(egl.render_node());
    // SAFETY: `mpv` is initialized and outlives the thread (start's contract); `egl` is current
    // and boxed (stable address), and is declared before `context`, so it drops after it.
    let context = match unsafe {
        RenderContext::create(&input.lib, input.mpv as *mut RawMpvHandle, &egl, wl_display)
    } {
        Ok(context) => context,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    context.set_update_callback(&shared);
    let _ = ready.send(Ok(()));

    let mut size = (input.width.max(1), input.height.max(1));
    loop {
        let wake = shared.wait();
        if wake.stop {
            break;
        }
        let resized = wake.resize.is_some();
        if let Some(new_size) = wake.resize {
            size = (new_size.0.max(1), new_size.1.max(1));
            egl.resize(size.0, size.1);
        }
        let flags = context.update();
        if resized || flags & MPV_RENDER_UPDATE_FRAME != 0 {
            // Asked before rendering, which consumes the queued frame.
            let video = !shared.presented.load(Ordering::Relaxed) && context.has_video_frame();
            if let Err(err) = context.render(size.0, size.1) {
                tracing::error!(error = %err, "video rendering failed; stopping the render thread");
                break;
            }
            match egl.swap() {
                Ok(()) => {}
                // The owner of the Wayland connection reports this and shuts the player down.
                Err(SwapError::DisplayLost) => {
                    tracing::debug!("the display is gone; stopping the render thread");
                    break;
                }
                Err(SwapError::Egl(code)) => {
                    tracing::error!(code, "eglSwapBuffers failed; stopping the render thread");
                    break;
                }
            }
            if video {
                shared.presented.store(true, Ordering::Release);
            }
        }
    }
    // `context` drops first (callback cleared, render context freed with GL current), then `egl`.
    drop(context);
    drop(egl);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_signal_has_no_work() {
        assert_eq!(RenderSignal::default().take(), None);
    }

    #[test]
    fn dirty_and_resize_are_taken_once() {
        let mut signal = RenderSignal {
            dirty: true,
            resize: Some((1280, 720)),
            ..RenderSignal::default()
        };
        assert_eq!(
            signal.take(),
            Some(Wake {
                stop: false,
                resize: Some((1280, 720)),
                update: true
            })
        );
        assert_eq!(signal.take(), None);
    }

    #[test]
    fn stop_stays_set_and_is_reported_with_pending_work() {
        let mut signal = RenderSignal {
            stop: true,
            dirty: true,
            ..RenderSignal::default()
        };
        assert_eq!(
            signal.take().map(|w| (w.stop, w.update)),
            Some((true, true))
        );
        assert_eq!(signal.take().map(|w| w.stop), Some(true));
    }

    #[test]
    fn posted_work_wakes_a_waiting_thread() {
        let shared = Arc::new(RenderShared {
            signal: Mutex::new(RenderSignal::default()),
            wake: Condvar::new(),
            presented: AtomicBool::new(false),
        });
        let waiter = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || shared.wait())
        };
        std::thread::sleep(Duration::from_millis(20));
        shared.post(|signal| signal.resize = Some((640, 360)));
        let wake = waiter.join().expect("waiter");
        assert_eq!(wake.resize, Some((640, 360)));
    }
}
