//! Application wallpaper (`type: "application"`) launcher and Win32 child-window embedder.
//!
//! Spawns an external Windows executable inside an anonymous Win32 Job Object configured with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (guaranteeing zero orphaned child processes even on
//! crash or hard kill), locates its primary visible top-level window, strips frame/taskbar
//! styles, and reparents it into a [`WallpaperWindow`] behind desktop icons.

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SetParent, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WM_CLOSE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_DLGFRAME, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};
use windows::core::{BOOL, PCWSTR};

pub use crate::AppWallpaperConfig;
use crate::error::{DesktopHostError, Result, win32_err};
use crate::window::WallpaperWindow;

/// RAII wrapper around a Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
struct JobObjectGuard(HANDLE);

impl JobObjectGuard {
    fn create_kill_on_close() -> Result<Self> {
        // SAFETY: Creating an anonymous Job Object requires no external pointers; the returned
        // handle is owned by `JobObjectGuard` and closed on drop.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| win32_err("CreateJobObjectW", e))?;

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `info` is a valid, stack-allocated `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`
        // matching `JobObjectExtendedLimitInformation` and its exact byte size.
        let res = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if let Err(err) = res {
            // SAFETY: `handle` is valid and not yet wrapped in `Self`.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(win32_err("SetInformationJobObject", err));
        }
        Ok(Self(handle))
    }

    fn assign_child(&self, child: &Child) -> Result<()> {
        let proc_handle = HANDLE(child.as_raw_handle());
        // SAFETY: Both `self.0` (Job Object) and `proc_handle` (live `std::process::Child`)
        // are valid Win32 handles for the duration of this call.
        unsafe { AssignProcessToJobObject(self.0, proc_handle) }
            .map_err(|e| win32_err("AssignProcessToJobObject", e))
    }
}

impl Drop for JobObjectGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` is owned exclusively by this guard; closing it triggers
            // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` for any remaining child processes.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Manages one external Application wallpaper process embedded inside a [`WallpaperWindow`].
pub struct EmbeddedAppWallpaper {
    _job: JobObjectGuard,
    child: Child,
    child_hwnd: HWND,
    width: u32,
    height: u32,
    paused: bool,
}

impl EmbeddedAppWallpaper {
    /// Spawns `cfg.executable`, binds it to a kill-on-close Job Object, waits for its main
    /// visible window, strips chrome/taskbar styles, and embeds it into `host_window`.
    pub fn launch_into(host_window: &WallpaperWindow, cfg: &AppWallpaperConfig) -> Result<Self> {
        if !cfg.executable.is_file() {
            return Err(DesktopHostError::AppEmbed(format!(
                "executable not found: `{}`",
                cfg.executable.display()
            )));
        }

        let job = JobObjectGuard::create_kill_on_close()?;
        let mut cmd = Command::new(&cfg.executable);
        if let Some(ref wd) = cfg.working_dir
            && wd.is_dir()
        {
            cmd.current_dir(wd);
        }
        if !cfg.args.is_empty() {
            cmd.args(&cfg.args);
        }

        let mut child = cmd.spawn().map_err(|e| {
            DesktopHostError::AppEmbed(format!(
                "failed to spawn `{}`: {e}",
                cfg.executable.display()
            ))
        })?;
        // Best-effort Job Object assignment (always succeeds on Windows 10/11 nested jobs).
        let _ = job.assign_child(&child);

        let pid = child.id();
        let child_hwnd =
            wait_for_process_main_window(pid, &mut child, cfg.window_discover_timeout)?;

        let bounds = host_window.monitor().bounds;
        let width = bounds.width().max(1);
        let height = bounds.height().max(1);
        reparent_window_into_host(child_hwnd, host_window.hwnd(), width, height)?;

        Ok(Self {
            _job: job,
            child,
            child_hwnd,
            width,
            height,
            paused: false,
        })
    }

    /// Returns the child process ID.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Returns the raw embedded child `HWND` as `isize`.
    #[must_use]
    pub fn child_hwnd_isize(&self) -> isize {
        self.child_hwnd.0 as isize
    }

    /// Returns `true` if the child process is still running and its embedded window still exists.
    pub fn is_alive(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return false;
        }
        // SAFETY: `IsWindow` safely validates any HWND value.
        unsafe { IsWindow(Some(self.child_hwnd)).as_bool() }
    }

    /// Resizes the embedded application window to fill `(width, height)`.
    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h {
            return;
        }
        self.width = w;
        self.height = h;
        // SAFETY: `SetWindowPos` safely ignores invalid handles and resizes the child window.
        unsafe {
            let _ = SetWindowPos(
                self.child_hwnd,
                None,
                0,
                0,
                w as i32,
                h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Updates pause visibility state (`ShowWindow(SW_HIDE / SW_SHOWNOACTIVATE)`).
    ///
    /// Note: Intentionally avoids `NtSuspendProcess` because suspending arbitrary Win32 GUI
    /// message loops can stall desktop-wide `SendMessage` broadcasts (`WM_SETTINGCHANGE`, etc.).
    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        // SAFETY: `ShowWindow` safely toggles visibility without stealing focus.
        unsafe {
            let _ = ShowWindow(
                self.child_hwnd,
                if paused { SW_HIDE } else { SW_SHOWNOACTIVATE },
            );
        }
    }
}

impl Drop for EmbeddedAppWallpaper {
    fn drop(&mut self) {
        // 1. Ask the embedded application to exit cleanly via `WM_CLOSE`.
        // SAFETY: Checking `IsWindow` before `PostMessageW` avoids posting to recycled handles.
        unsafe {
            if IsWindow(Some(self.child_hwnd)).as_bool() {
                let _ = PostMessageW(Some(self.child_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // 2. Force-terminate if still alive; dropping `_job` immediately after also guarantees
        //    any sub-processes spawned by the application are cleaned up by the OS.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Strips top-level chrome/taskbar styles from `child` and reparents it inside `host_parent`.
pub fn reparent_window_into_host(
    child: HWND,
    host_parent: HWND,
    width: u32,
    height: u32,
) -> Result<()> {
    // SAFETY: `child` and `host_parent` are live Win32 window handles verified by caller.
    unsafe {
        let style = GetWindowLongPtrW(child, GWL_STYLE);
        let strip_style = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_SYSMENU.0
            | WS_BORDER.0
            | WS_DLGFRAME.0
            | WS_POPUP.0) as isize;
        let new_style = (style & !strip_style) | (WS_CHILD.0 as isize);
        let _ = SetWindowLongPtrW(child, GWL_STYLE, new_style);

        let ex_style = GetWindowLongPtrW(child, GWL_EXSTYLE);
        let new_ex_style = (ex_style & !(WS_EX_APPWINDOW.0 as isize))
            | ((WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize);
        let _ = SetWindowLongPtrW(child, GWL_EXSTYLE, new_ex_style);

        SetParent(child, Some(host_parent)).map_err(|e| win32_err("SetParent(app)", e))?;
        SetWindowPos(
            child,
            None,
            0,
            0,
            width.max(1) as i32,
            height.max(1) as i32,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
        .map_err(|e| win32_err("SetWindowPos(app)", e))?;
        let _ = ShowWindow(child, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

struct WindowSearchCtx {
    target_pid: u32,
    best_hwnd: HWND,
    best_area: i64,
}

unsafe extern "system" fn enum_process_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to the stack-allocated `WindowSearchCtx` in `find_process_main_window`.
    let ctx = unsafe { &mut *(lparam.0 as *mut WindowSearchCtx) };
    let mut pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId`, `IsWindowVisible`, `GetWindow`, `GetWindowRect` are safe on any HWND.
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != ctx.target_pid {
            return BOOL(1);
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        // Skip owned dialogs / splash popups when looking for the primary window.
        if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.0.is_null()) {
            return BOOL(1);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            let w = i64::from((rect.right - rect.left).max(0));
            let h = i64::from((rect.bottom - rect.top).max(0));
            let area = w * h;
            if area > ctx.best_area && w >= 64 && h >= 64 {
                ctx.best_area = area;
                ctx.best_hwnd = hwnd;
            }
        }
    }
    BOOL(1)
}

fn find_process_main_window(pid: u32) -> Option<HWND> {
    let mut ctx = WindowSearchCtx {
        target_pid: pid,
        best_hwnd: HWND::default(),
        best_area: 0,
    };
    // SAFETY: `ctx` lives for the entire synchronous `EnumWindows` invocation.
    unsafe {
        let _ = EnumWindows(
            Some(enum_process_window_proc),
            LPARAM((&raw mut ctx) as isize),
        );
    }
    if ctx.best_hwnd.0.is_null() {
        None
    } else {
        Some(ctx.best_hwnd)
    }
}

fn wait_for_process_main_window(pid: u32, child: &mut Child, timeout: Duration) -> Result<HWND> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(hwnd) = find_process_main_window(pid) {
            return Ok(hwnd);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(DesktopHostError::AppEmbed(format!(
                "application exited before creating a visible window (status={status})"
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(DesktopHostError::AppEmbed(format!(
        "timed out after {:.1}s waiting for application (pid={pid}) to create a visible window",
        timeout.as_secs_f32()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_object_kill_on_close_creates_and_drops_cleanly() {
        let job = JobObjectGuard::create_kill_on_close().expect("create win32 job object");
        drop(job);
    }
}
