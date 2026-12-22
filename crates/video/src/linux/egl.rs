//! EGL setup on a Wayland surface for the libmpv render API.
//!
//! `libEGL` is loaded at runtime through `khronos-egl` (`dynamic` feature) and
//! `libwayland-egl.so.1` through `libloading`, so no EGL or `wayland-egl` development package
//! is needed to build. An [`EglWindow`] owns a `wl_egl_window`, an EGL window surface and an
//! OpenGL context; it is created, made current, used and dropped on the render thread only.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use khronos_egl as egl;
use libloading::Library;

use crate::error::{Result, VideoError};

/// `EGL_PLATFORM_WAYLAND_KHR` from `EGL_KHR_platform_wayland` / EGL 1.5.
const EGL_PLATFORM_WAYLAND_KHR: egl::Enum = 0x31D8;

/// `EGL_DEVICE_EXT` from `EGL_EXT_device_query`.
const EGL_DEVICE_EXT: i32 = 0x322C;

/// `EGL_DRM_RENDER_NODE_FILE_EXT` from `EGL_EXT_device_drm_render_node`.
const EGL_DRM_RENDER_NODE_FILE_EXT: i32 = 0x3377;

/// `eglQueryDisplayAttribEXT(EGLDisplay, EGLint, EGLAttrib*)`.
type FnQueryDisplayAttrib = unsafe extern "system" fn(*mut c_void, i32, *mut isize) -> u32;
/// `eglQueryDeviceStringEXT(EGLDeviceEXT, EGLint)`.
type FnQueryDeviceString = unsafe extern "system" fn(*mut c_void, i32) -> *const c_char;

/// `EGL_SUCCESS`: what `eglGetError` reports when a call failed without recording why.
const EGL_SUCCESS: c_int = 0x3000;

/// The EGL calls made after setup, resolved directly from `libEGL`.
///
/// `khronos-egl` panics when a call fails and `eglGetError` still reports `EGL_SUCCESS`, which is
/// what `eglSwapBuffers` does once the compositor connection is gone. Presenting and teardown must
/// survive that, so they use these pointers instead.
struct LateCalls {
    // Keeps the library mapped for the lifetime of the function pointers.
    _lib: Library,
    swap_buffers: unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32,
    make_current:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u32,
    destroy_surface: unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32,
    destroy_context: unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32,
    terminate: unsafe extern "system" fn(*mut c_void) -> u32,
    get_error: unsafe extern "system" fn() -> c_int,
}

impl LateCalls {
    fn load() -> Result<Self> {
        // SAFETY: Loading the system `libEGL`; only plain C functions are resolved.
        let lib = ["libEGL.so.1", "libEGL.so"]
            .iter()
            .find_map(|name| unsafe { Library::new(*name) }.ok())
            .ok_or_else(|| VideoError::Render("libEGL.so.1 could not be loaded".into()))?;
        let missing =
            |err: libloading::Error| VideoError::Render(format!("libEGL is incomplete: {err}"));
        // SAFETY: The signatures match `egl.h`; `lib` is stored next to the pointers.
        unsafe {
            let swap_buffers = *lib.get(b"eglSwapBuffers\0").map_err(missing)?;
            let make_current = *lib.get(b"eglMakeCurrent\0").map_err(missing)?;
            let destroy_surface = *lib.get(b"eglDestroySurface\0").map_err(missing)?;
            let destroy_context = *lib.get(b"eglDestroyContext\0").map_err(missing)?;
            let terminate = *lib.get(b"eglTerminate\0").map_err(missing)?;
            let get_error = *lib.get(b"eglGetError\0").map_err(missing)?;
            Ok(Self {
                _lib: lib,
                swap_buffers,
                make_current,
                destroy_surface,
                destroy_context,
                terminate,
                get_error,
            })
        }
    }
}

/// Why presenting a frame failed.
#[derive(Debug)]
pub(crate) enum SwapError {
    /// EGL gave no error code: the connection to the compositor is gone.
    DisplayLost,
    /// Any other `eglGetError` code.
    Egl(c_int),
}

impl SwapError {
    fn from_code(code: c_int) -> Self {
        if code == EGL_SUCCESS {
            Self::DisplayLost
        } else {
            Self::Egl(code)
        }
    }
}

/// `wl_egl_window_create(struct wl_surface*, int, int)`.
type FnWindowCreate = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *mut c_void;
/// `wl_egl_window_resize(struct wl_egl_window*, int, int, int, int)`.
type FnWindowResize = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int);
/// `wl_egl_window_destroy(struct wl_egl_window*)`.
type FnWindowDestroy = unsafe extern "C" fn(*mut c_void);

/// The three `libwayland-egl` entry points this module needs.
struct WaylandEglLib {
    // Keeps the library mapped for the lifetime of the function pointers.
    _lib: Library,
    create: FnWindowCreate,
    resize: FnWindowResize,
    destroy: FnWindowDestroy,
}

impl WaylandEglLib {
    fn load() -> Result<Self> {
        // SAFETY: Loading the system `libwayland-egl`; only plain C functions are resolved.
        let lib = ["libwayland-egl.so.1", "libwayland-egl.so"]
            .iter()
            .find_map(|name| unsafe { Library::new(*name) }.ok())
            .ok_or_else(|| VideoError::Render("libwayland-egl.so.1 could not be loaded".into()))?;
        let missing = |name: &str, err: libloading::Error| {
            VideoError::Render(format!("libwayland-egl is missing `{name}`: {err}"))
        };
        // SAFETY: The signatures match `wayland-egl-core.h`; `lib` is stored next to the pointers.
        unsafe {
            let create = *lib
                .get::<FnWindowCreate>(b"wl_egl_window_create\0")
                .map_err(|e| missing("wl_egl_window_create", e))?;
            let resize = *lib
                .get::<FnWindowResize>(b"wl_egl_window_resize\0")
                .map_err(|e| missing("wl_egl_window_resize", e))?;
            let destroy = *lib
                .get::<FnWindowDestroy>(b"wl_egl_window_destroy\0")
                .map_err(|e| missing("wl_egl_window_destroy", e))?;
            Ok(Self {
                _lib: lib,
                create,
                resize,
                destroy,
            })
        }
    }
}

/// The `EGLDisplay` of one `wl_display`, shared by every [`EglWindow`] on that connection.
///
/// EGL hands out one display handle per native display, and `eglTerminate` invalidates it for
/// everyone, so it is reference counted: the last window to go away terminates it.
struct SharedDisplay {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    late: LateCalls,
    /// The `wl_display` pointer this display was created for (the registry key).
    key: usize,
}

// SAFETY: EGL entry points and `EGLDisplay` handles are process-global and thread-safe per the
// EGL specification; the dynamically loaded function table is immutable.
unsafe impl Send for SharedDisplay {}
// SAFETY: See above; all access goes through thread-safe EGL calls.
unsafe impl Sync for SharedDisplay {}

/// Live shared displays by `wl_display` pointer. The mutex also serializes creation against the
/// final `eglTerminate`, so a display is never terminated under a new user.
static DISPLAYS: Mutex<Vec<(usize, Weak<SharedDisplay>)>> = Mutex::new(Vec::new());

impl SharedDisplay {
    /// Returns the shared display for `wl_display`, creating and initializing it if needed.
    ///
    /// # Safety
    ///
    /// `wl_display` must be a live `wl_display*`.
    unsafe fn acquire(wl_display: *mut c_void) -> Result<Arc<Self>> {
        let key = wl_display as usize;
        let mut registry = DISPLAYS.lock().unwrap_or_else(PoisonError::into_inner);
        registry.retain(|(_, weak)| weak.strong_count() > 0);
        if let Some(shared) = registry
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, weak)| weak.upgrade())
        {
            return Ok(shared);
        }
        let render_err =
            |what: &str, err: &dyn std::fmt::Display| VideoError::Render(format!("{what}: {err}"));
        // SAFETY: Loads the system libEGL; the instance is stored in the returned value.
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
            .map_err(|e| render_err("libEGL could not be loaded", &e))?;
        // SAFETY: Caller guarantees `wl_display` is a live `wl_display*`.
        let display = unsafe {
            egl.get_platform_display(EGL_PLATFORM_WAYLAND_KHR, wl_display, &[egl::ATTRIB_NONE])
        }
        .map_err(|e| render_err("eglGetPlatformDisplay(wayland)", &e))?;
        let late = LateCalls::load()?;
        egl.initialize(display)
            .map_err(|e| render_err("eglInitialize", &e))?;
        let shared = Arc::new(Self {
            egl,
            display,
            late,
            key,
        });
        registry.push((key, Arc::downgrade(&shared)));
        Ok(shared)
    }
}

impl Drop for SharedDisplay {
    fn drop(&mut self) {
        let mut registry = DISPLAYS.lock().unwrap_or_else(PoisonError::into_inner);
        // A new user may have registered the same display while this drop waited for the lock:
        // then the display must stay initialized.
        if registry
            .iter()
            .any(|(k, weak)| *k == self.key && weak.strong_count() > 0)
        {
            return;
        }
        registry.retain(|(k, _)| *k != self.key);
        // SAFETY: `display` was initialized by `acquire` and has no other user left.
        unsafe { (self.late.terminate)(self.display.as_ptr()) };
    }
}

/// An EGL window surface plus OpenGL context on a Wayland `wl_surface`.
///
/// Not `Send`: it must stay on the thread that creates and uses it.
pub(crate) struct EglWindow {
    context: egl::Context,
    surface: egl::Surface,
    wl_window: NonNull<c_void>,
    wl_egl: WaylandEglLib,
    // Last field: dropped after the explicit teardown in `Drop::drop`.
    shared: Arc<SharedDisplay>,
}

impl EglWindow {
    /// Creates the EGL objects for `wl_surface` at `width` x `height` pixels (clamped to 1).
    ///
    /// # Safety
    ///
    /// `wl_display` and `wl_surface` must be valid `wl_display` / `wl_surface` pointers from the
    /// same connection, and must stay valid until the returned value is dropped.
    pub(crate) unsafe fn create(
        wl_display: *mut c_void,
        wl_surface: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let render_err =
            |what: &str, err: &dyn std::fmt::Display| VideoError::Render(format!("{what}: {err}"));
        // SAFETY: Caller guarantees `wl_display` is a live `wl_display*`.
        let shared = unsafe { SharedDisplay::acquire(wl_display) }?;
        let egl = &shared.egl;
        let display = shared.display;
        egl.bind_api(egl::OPENGL_API)
            .map_err(|e| render_err("eglBindAPI(OpenGL)", &e))?;
        let config = egl
            .choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    egl::WINDOW_BIT,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_BIT,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    egl::NONE,
                ],
            )
            .map_err(|e| render_err("eglChooseConfig", &e))?
            .ok_or_else(|| VideoError::Render("no matching EGL config".into()))?;
        // Load libwayland-egl before creating any EGL object, so a missing library leaks nothing.
        let wl_egl = WaylandEglLib::load()?;
        let context = egl
            .create_context(display, config, None, &[egl::NONE])
            .map_err(|e| render_err("eglCreateContext", &e))?;
        // Destroys the context again on the error paths below (the `shared` display is released
        // when it drops).
        let destroy_context = || {
            let _ = egl.destroy_context(display, context);
        };

        // SAFETY: Caller guarantees `wl_surface` is a live `wl_surface*`.
        let raw_window =
            unsafe { (wl_egl.create)(wl_surface, width.max(1) as c_int, height.max(1) as c_int) };
        let Some(wl_window) = NonNull::new(raw_window) else {
            destroy_context();
            return Err(VideoError::Render(
                "wl_egl_window_create returned null".into(),
            ));
        };
        // SAFETY: `wl_window` is a live `wl_egl_window*` of the platform `display` belongs to.
        let surface = unsafe {
            egl.create_platform_window_surface(
                display,
                config,
                wl_window.as_ptr(),
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(|e| {
            // SAFETY: `wl_window` was just created here and is not used afterwards.
            unsafe { (wl_egl.destroy)(wl_window.as_ptr()) };
            destroy_context();
            render_err("eglCreatePlatformWindowSurface", &e)
        })?;
        Ok(Self {
            context,
            surface,
            wl_window,
            wl_egl,
            shared,
        })
    }

    /// Makes the context current on the calling thread and sets swap interval 0.
    ///
    /// Interval 1 would pace `eglSwapBuffers` by the compositor's frame callbacks, but GNOME stops
    /// sending them while the surface is not shown (for example in the Activities overview), so
    /// the swap would block the render thread and make shutdown hang. mpv already schedules a
    /// frame only when one is due, so an unthrottled swap costs one commit per video frame.
    pub(crate) fn make_current(&self) -> Result<()> {
        self.shared
            .egl
            .make_current(
                self.shared.display,
                Some(self.surface),
                Some(self.surface),
                Some(self.context),
            )
            .map_err(|e| VideoError::Render(format!("eglMakeCurrent: {e}")))?;
        if let Err(err) = self.shared.egl.swap_interval(self.shared.display, 0) {
            tracing::warn!(error = %err, "eglSwapInterval(0) failed; swaps may block while hidden");
        }
        Ok(())
    }

    /// Presents the back buffer (does not wait for the compositor with swap interval 0).
    pub(crate) fn swap(&self) -> std::result::Result<(), SwapError> {
        let late = &self.shared.late;
        // SAFETY: `display` and `surface` are live handles owned by `self`.
        if unsafe { (late.swap_buffers)(self.shared.display.as_ptr(), self.surface.as_ptr()) } != 0
        {
            return Ok(());
        }
        // SAFETY: `eglGetError` takes no arguments and reads this thread's error state.
        Err(SwapError::from_code(unsafe { (late.get_error)() }))
    }

    /// Resizes the native window; EGL picks the new size up on the next swap.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        // SAFETY: `wl_window` is the live `wl_egl_window*` owned by `self`.
        unsafe {
            (self.wl_egl.resize)(
                self.wl_window.as_ptr(),
                width.max(1) as c_int,
                height.max(1) as c_int,
                0,
                0,
            );
        }
    }

    /// The DRM render node of the GPU this context draws on, from `EGL_EXT_device_query` and
    /// `EGL_EXT_device_drm_render_node`; `None` when EGL does not say.
    pub(crate) fn render_node(&self) -> Option<PathBuf> {
        let egl = &self.shared.egl;
        let client = egl
            .query_string(None, egl::EXTENSIONS)
            .ok()?
            .to_str()
            .ok()?;
        if !client.contains("EGL_EXT_device_query") && !client.contains("EGL_EXT_device_base") {
            return None;
        }
        let attrib = egl.get_proc_address("eglQueryDisplayAttribEXT")?;
        let string = egl.get_proc_address("eglQueryDeviceStringEXT")?;
        // SAFETY: the client extension above provides both functions with these signatures.
        let (attrib, string) = unsafe {
            (
                std::mem::transmute::<extern "system" fn(), FnQueryDisplayAttrib>(attrib),
                std::mem::transmute::<extern "system" fn(), FnQueryDeviceString>(string),
            )
        };
        let mut device = 0isize;
        // SAFETY: `display` is an initialized display and `device` outlives the call.
        if unsafe { attrib(self.shared.display.as_ptr(), EGL_DEVICE_EXT, &mut device) } == 0 {
            return None;
        }
        // SAFETY: `device` is the `EGLDeviceEXT` just returned; an unsupported name yields null.
        let node = unsafe { string(device as *mut c_void, EGL_DRM_RENDER_NODE_FILE_EXT) };
        if node.is_null() {
            return None;
        }
        // SAFETY: a non-null result is a NUL-terminated string owned by EGL.
        let node = unsafe { CStr::from_ptr(node) };
        Some(PathBuf::from(node.to_str().ok()?))
    }

    /// Resolves an OpenGL function through `eglGetProcAddress`; null when unknown.
    pub(crate) fn proc_address(&self, name: &str) -> *mut c_void {
        self.shared
            .egl
            .get_proc_address(name)
            .map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }
}

impl Drop for EglWindow {
    fn drop(&mut self) {
        let late = &self.shared.late;
        let display = self.shared.display.as_ptr();
        let none = std::ptr::null_mut();
        // SAFETY: `display`, `surface` and `context` are live handles owned by `self`; releasing
        // the current context passes `EGL_NO_SURFACE` and `EGL_NO_CONTEXT` (null). Failures are
        // ignored: there is nothing left to do with them.
        unsafe {
            (late.make_current)(display, none, none, none);
            (late.destroy_surface)(display, self.surface.as_ptr());
            (late.destroy_context)(display, self.context.as_ptr());
        }
        // SAFETY: The EGL surface is gone, so nothing references the `wl_egl_window` anymore.
        unsafe { (self.wl_egl.destroy)(self.wl_window.as_ptr()) };
        // The display itself is terminated by `SharedDisplay::drop` when the last window is gone.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_without_an_error_code_means_the_display_is_lost() {
        assert!(matches!(
            SwapError::from_code(EGL_SUCCESS),
            SwapError::DisplayLost
        ));
        // `EGL_BAD_SURFACE`.
        assert!(matches!(
            SwapError::from_code(0x300D),
            SwapError::Egl(0x300D)
        ));
    }
}
