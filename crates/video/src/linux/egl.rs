//! EGL setup on a Wayland surface for the libmpv render API.
//!
//! `libEGL` is loaded at runtime through `khronos-egl` (`dynamic` feature) and
//! `libwayland-egl.so.1` through `libloading`, so no EGL or `wayland-egl` development package
//! is needed to build. An [`EglWindow`] owns a `wl_egl_window`, an EGL window surface and an
//! OpenGL context; it is created, made current, used and dropped on the render thread only.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

use khronos_egl as egl;
use libloading::Library;

use crate::error::{Result, VideoError};

/// `EGL_PLATFORM_WAYLAND_KHR` from `EGL_KHR_platform_wayland` / EGL 1.5.
const EGL_PLATFORM_WAYLAND_KHR: egl::Enum = 0x31D8;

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

/// An EGL window surface plus OpenGL context on a Wayland `wl_surface`.
///
/// Not `Send`: it must stay on the thread that creates and uses it.
pub(crate) struct EglWindow {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    wl_window: NonNull<c_void>,
    wl_egl: WaylandEglLib,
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
        // SAFETY: Loads the system libEGL; the instance is stored in the returned value.
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
            .map_err(|e| render_err("libEGL could not be loaded", &e))?;
        // SAFETY: Caller guarantees `wl_display` is a live `wl_display*`.
        let display = unsafe {
            egl.get_platform_display(EGL_PLATFORM_WAYLAND_KHR, wl_display, &[egl::ATTRIB_NONE])
        }
        .map_err(|e| render_err("eglGetPlatformDisplay(wayland)", &e))?;
        egl.initialize(display)
            .map_err(|e| render_err("eglInitialize", &e))?;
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
        let context = egl
            .create_context(display, config, None, &[egl::NONE])
            .map_err(|e| render_err("eglCreateContext", &e))?;

        let wl_egl = WaylandEglLib::load()?;
        // SAFETY: Caller guarantees `wl_surface` is a live `wl_surface*`.
        let raw_window =
            unsafe { (wl_egl.create)(wl_surface, width.max(1) as c_int, height.max(1) as c_int) };
        let wl_window = NonNull::new(raw_window)
            .ok_or_else(|| VideoError::Render("wl_egl_window_create returned null".into()))?;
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
            render_err("eglCreatePlatformWindowSurface", &e)
        })?;
        Ok(Self {
            egl,
            display,
            context,
            surface,
            wl_window,
            wl_egl,
        })
    }

    /// Makes the context current on the calling thread and sets swap interval 0.
    ///
    /// Interval 1 would pace `eglSwapBuffers` by the compositor's frame callbacks, but GNOME stops
    /// sending them while the surface is not shown (for example in the Activities overview), so
    /// the swap would block the render thread and make shutdown hang. mpv already schedules a
    /// frame only when one is due, so an unthrottled swap costs one commit per video frame.
    pub(crate) fn make_current(&self) -> Result<()> {
        self.egl
            .make_current(
                self.display,
                Some(self.surface),
                Some(self.surface),
                Some(self.context),
            )
            .map_err(|e| VideoError::Render(format!("eglMakeCurrent: {e}")))?;
        if let Err(err) = self.egl.swap_interval(self.display, 0) {
            tracing::warn!(error = %err, "eglSwapInterval(0) failed; swaps may block while hidden");
        }
        Ok(())
    }

    /// Presents the back buffer (does not wait for the compositor with swap interval 0).
    pub(crate) fn swap(&self) -> Result<()> {
        self.egl
            .swap_buffers(self.display, self.surface)
            .map_err(|e| VideoError::Render(format!("eglSwapBuffers: {e}")))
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

    /// Resolves an OpenGL function through `eglGetProcAddress`; null when unknown.
    pub(crate) fn proc_address(&self, name: &str) -> *mut c_void {
        self.egl
            .get_proc_address(name)
            .map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }
}

impl Drop for EglWindow {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.surface);
        let _ = self.egl.destroy_context(self.display, self.context);
        // SAFETY: The EGL surface is gone, so nothing references the `wl_egl_window` anymore.
        unsafe { (self.wl_egl.destroy)(self.wl_window.as_ptr()) };
        let _ = self.egl.terminate(self.display);
    }
}
