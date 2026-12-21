//! Pure mapping from what Linux reports (shell window state, logind, UPower) onto the shared
//! [`PauseSignals`] consumed by [`crate::evaluate_pause_states`].
//!
//! Window state comes from the GNOME Shell extension or from
//! `zwlr_foreign_toplevel_manager_v1`; session lock and power come from `system.rs`.
//! App rules name a program; rules written on Windows carry `.exe`, so a Linux process matches
//! a rule by its basename with or without that suffix.

use std::fs;

use crate::{AppPauseRule, MonitorInfo, PauseSignals, PixelRect};

/// Session and power facts from the system bus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SystemState {
    /// logind `LockedHint` of this user's session.
    pub session_locked: bool,
    /// The active power profile is `power-saver`.
    pub power_saver: bool,
    /// UPower `OnBattery`.
    pub on_battery: bool,
}

/// Window coverage of one monitor on the active workspace (minimized windows do not count).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MonitorWindows {
    /// Connector name, matching [`MonitorInfo::device_name`].
    pub connector: String,
    /// A fullscreen window is present.
    pub fullscreen: bool,
    /// A maximized window is present.
    pub maximized: bool,
}

/// How the application owning the focused window can be identified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AppIdentity {
    /// Process id (GNOME extension).
    Pid(u32),
    /// Wayland `app_id` (foreign-toplevel protocol, which has no process id).
    AppId(String),
}

/// The focused application window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FocusedWindow {
    /// Connector of the monitor showing it.
    pub connector: String,
    /// The window is fullscreen.
    pub fullscreen: bool,
    /// The window is maximized.
    pub maximized: bool,
    /// The window covers the whole monitor (fullscreen, or an unmaximized window of that size).
    pub covers: bool,
    /// Owning application.
    pub app: AppIdentity,
}

/// Everything the compositor side reports about windows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ShellState {
    /// The shell shows its lock screen.
    pub locked: bool,
    /// Per-monitor coverage.
    pub monitors: Vec<MonitorWindows>,
    /// Focused window, if an application window has the focus.
    pub focus: Option<FocusedWindow>,
}

/// Returns the rectangle the shared evaluator tests for borderless fullscreen: the monitor's
/// bounds when the focused window covers it, else an empty one.
fn focus_rect(focus: &FocusedWindow, monitor: &MonitorInfo) -> PixelRect {
    let bounds = monitor.bounds;
    if focus.fullscreen || focus.covers {
        bounds
    } else {
        PixelRect::new(bounds.left, bounds.top, bounds.left, bounds.top)
    }
}

/// Lowercases `name` and drops a `.exe` suffix.
fn stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .map_or_else(|| lower.clone(), str::to_owned)
}

/// Picks the value for [`PauseSignals::foreground_exe`] from the process' possible names: the
/// `exe_name` of the first rule that names one of them, else the first name.
#[must_use]
pub(crate) fn match_exe_name(candidates: &[String], rules: &[AppPauseRule]) -> Option<String> {
    let stems: Vec<String> = candidates.iter().map(|name| stem(name)).collect();
    rules
        .iter()
        .find(|rule| stems.contains(&stem(&rule.exe_name)))
        .map(|rule| rule.exe_name.clone())
        .or_else(|| candidates.first().map(|name| name.to_ascii_lowercase()))
}

/// Returns the last component of a Unix or Windows (Wine) path.
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path).trim()
}

/// Returns the names an application may be known by: the `/proc/<pid>/exe` basename, the
/// `argv[0]` basename (the `.exe` under Wine) and `comm`; or the `app_id` and its last
/// reverse-DNS component.
#[must_use]
pub(crate) fn app_names(app: &AppIdentity) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |name: &str| {
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    };
    match app {
        AppIdentity::Pid(0) => {}
        AppIdentity::Pid(pid) => {
            if let Ok(path) = fs::read_link(format!("/proc/{pid}/exe")) {
                let path = path.to_string_lossy();
                push(basename(path.trim_end_matches(" (deleted)")));
            }
            if let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) {
                let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
                push(basename(&String::from_utf8_lossy(argv0)));
            }
            if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
                push(comm.trim());
            }
        }
        AppIdentity::AppId(id) => {
            push(id);
            push(id.rsplit('.').next().unwrap_or(id));
        }
    }
    names
}

/// Combines the reports into the signals of the shared pause evaluator.
///
/// `exclusive_fullscreen` has no Wayland counterpart and is always `false`. A fullscreen window
/// also counts as maximized, as it covers the work area on Windows too.
#[must_use]
pub(crate) fn pause_signals(
    monitors: &[MonitorInfo],
    shell: Option<&ShellState>,
    system: SystemState,
    foreground_exe: Option<String>,
) -> PauseSignals {
    let find = |connector: &str| monitors.iter().find(|m| m.device_name == connector);
    let foreground_window = shell
        .and_then(|s| s.focus.as_ref())
        .and_then(|focus| find(&focus.connector).map(|m| (m.handle, focus_rect(focus, m))));
    let maximized_monitors = shell.map_or_else(Vec::new, |s| {
        s.monitors
            .iter()
            .filter(|w| w.fullscreen || w.maximized)
            .filter_map(|w| find(&w.connector).map(|m| m.handle))
            .collect()
    });
    PauseSignals {
        session_locked: system.session_locked || shell.is_some_and(|s| s.locked),
        // Windows' Battery Saver only engages on battery power; the `power-saver` profile is a
        // lasting choice that also exists on desktops.
        battery_saver_active: system.power_saver && system.on_battery,
        on_battery_power: system.on_battery,
        exclusive_fullscreen: false,
        foreground_window,
        foreground_exe,
        maximized_monitors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppRuleBehavior, PausePolicy, PauseReason, evaluate_app_rule_mute, evaluate_pause_states,
    };

    fn monitors() -> Vec<MonitorInfo> {
        [("Meta-0", 1, 0), ("Meta-1", 2, 1920)]
            .into_iter()
            .map(|(name, handle, left)| {
                let bounds = PixelRect::new(left, 0, left + 1920, 1080);
                MonitorInfo {
                    device_name: name.to_owned(),
                    handle,
                    bounds,
                    work_area: bounds,
                    dpi_x: 96,
                    dpi_y: 96,
                    is_primary: handle == 1,
                }
            })
            .collect()
    }

    fn shell(connector: &str, fullscreen: bool, maximized: bool) -> ShellState {
        ShellState {
            locked: false,
            monitors: vec![MonitorWindows {
                connector: connector.to_owned(),
                fullscreen,
                maximized,
            }],
            focus: Some(FocusedWindow {
                connector: connector.to_owned(),
                fullscreen,
                maximized,
                covers: fullscreen || !maximized,
                app: AppIdentity::Pid(0),
            }),
        }
    }

    fn reasons(shell: &ShellState, system: SystemState, policy: &PausePolicy) -> Vec<PauseReason> {
        let monitors = monitors();
        let signals = pause_signals(&monitors, Some(shell), system, None);
        evaluate_pause_states(&monitors, &signals, policy)
            .into_iter()
            .map(|(_, reason)| reason)
            .collect()
    }

    #[test]
    fn maximized_and_fullscreen_pause_only_their_monitor() {
        use PauseReason::{Active, BorderlessFullscreen, MaximizedWindow};
        let policy = PausePolicy::default();
        let none = SystemState::default();
        assert_eq!(
            reasons(&shell("Meta-1", false, true), none, &policy),
            [Active, MaximizedWindow]
        );
        assert_eq!(
            reasons(&shell("Meta-0", true, false), none, &policy),
            [BorderlessFullscreen, Active]
        );
        // A maximized window on a panel-less monitor is not borderless fullscreen.
        let no_maximized = PausePolicy {
            pause_on_maximized: false,
            ..PausePolicy::default()
        };
        assert_eq!(
            reasons(&shell("Meta-0", false, true), none, &no_maximized),
            [Active, Active]
        );
        // An ordinary window that covers the whole monitor is.
        assert_eq!(
            reasons(&shell("Meta-0", false, false), none, &no_maximized),
            [BorderlessFullscreen, Active]
        );
    }

    #[test]
    fn lock_from_either_source_and_power_pause_everything() {
        use PauseReason::{BatterySaver, OnBattery, SessionLocked};
        let policy = PausePolicy {
            pause_on_battery: true,
            ..PausePolicy::default()
        };
        let locked_shell = ShellState {
            locked: true,
            ..ShellState::default()
        };
        assert_eq!(
            reasons(&locked_shell, SystemState::default(), &policy),
            [SessionLocked; 2]
        );
        let system = |session_locked, power_saver, on_battery| SystemState {
            session_locked,
            power_saver,
            on_battery,
        };
        let idle = ShellState::default();
        assert_eq!(
            reasons(&idle, system(true, false, false), &policy),
            [SessionLocked; 2]
        );
        assert_eq!(
            reasons(&idle, system(false, true, true), &policy),
            [BatterySaver; 2]
        );
        // Power-saver on mains (or a desktop) does not pause.
        assert_eq!(
            reasons(&idle, system(false, true, false), &policy),
            [PauseReason::Active; 2]
        );
        assert_eq!(
            reasons(&idle, system(false, false, true), &policy),
            [OnBattery; 2]
        );
    }

    #[test]
    fn rules_match_with_or_without_the_exe_suffix() {
        let rule = |name: &str, behavior| AppPauseRule {
            exe_name: name.to_owned(),
            behavior,
        };
        let rules = vec![
            rule("vlc.exe", AppRuleBehavior::Mute),
            rule("obs", AppRuleBehavior::Pause),
        ];
        let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            match_exe_name(&names(&["VLC"]), &rules).as_deref(),
            Some("vlc.exe")
        );
        assert_eq!(
            match_exe_name(&names(&["wine64-preloader", "OBS.exe"]), &rules).as_deref(),
            Some("obs")
        );
        assert_eq!(
            match_exe_name(&names(&["Bash", "sh"]), &rules).as_deref(),
            Some("bash")
        );
        assert_eq!(match_exe_name(&[], &rules), None);

        let policy = PausePolicy {
            app_rules: rules.clone(),
            ..PausePolicy::default()
        };
        let exe = match_exe_name(&names(&["vlc"]), &rules);
        let signals = pause_signals(&monitors(), None, SystemState::default(), exe);
        assert!(evaluate_app_rule_mute(&signals, &policy));
    }

    #[test]
    fn process_and_app_id_names() {
        let own = app_names(&AppIdentity::Pid(std::process::id()));
        assert!(own[0].starts_with("frame_desktop_host"), "{own:?}");
        assert_eq!(
            app_names(&AppIdentity::AppId("org.videolan.vlc".to_owned())),
            ["org.videolan.vlc", "vlc"]
        );
        assert!(app_names(&AppIdentity::Pid(0)).is_empty());
        assert_eq!(basename("C:\\Games\\game.exe"), "game.exe");
    }
}
