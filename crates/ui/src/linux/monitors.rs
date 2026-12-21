//! Which workers to run while saved monitors are unplugged, and the Mutter
//! `org.gnome.Mutter.DisplayConfig` `MonitorsChanged` signal that says when to look again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use zbus::blocking::{Connection, MessageIterator};

const DISPLAY_CONFIG: &str = "org.gnome.Mutter.DisplayConfig";
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Connector names of the attached monitors; empty when they cannot be listed.
pub(crate) fn connected() -> BTreeSet<String> {
    frame_desktop_host::enumerate_monitors()
        .map(|ms| ms.into_iter().map(|m| m.device_name).collect())
        .unwrap_or_default()
}

/// The worker key to start for `key`, or `None` to skip it. An absent saved default monitor
/// becomes `"default"` (all monitors) unless a connected monitor has its own wallpaper, which
/// that would replace. The saved settings are not touched.
pub(crate) fn plan_target<'a>(
    key: &str,
    default_monitor: &str,
    mut assigned: impl Iterator<Item = &'a String>,
    connected: &BTreeSet<String>,
) -> Option<String> {
    if key == "default" || connected.is_empty() || connected.contains(key) {
        return Some(key.to_string());
    }
    (key == default_monitor && !assigned.any(|k| connected.contains(k)))
        .then(|| "default".to_string())
}

/// The workers that the saved `assignments` call for with the `connected` monitors, chosen the
/// same way as at startup.
pub(crate) fn desired_workers(
    assignments: &BTreeMap<String, PathBuf>,
    default_monitor: &str,
    connected: &BTreeSet<String>,
) -> BTreeMap<String, PathBuf> {
    let plan = |key: &str| plan_target(key, default_monitor, assignments.keys(), connected);
    if let Some(path) = assignments.get("default") {
        return plan(default_monitor)
            .map(|key| (key, path.clone()))
            .into_iter()
            .collect();
    }
    assignments
        .iter()
        .filter_map(|(key, path)| Some((plan(key)?, path.clone())))
        .collect()
}

fn listen() -> zbus::Result<()> {
    let connection = Connection::session()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(DISPLAY_CONFIG)?
        .member("MonitorsChanged")?
        .build();
    for message in MessageIterator::for_match_rule(rule, &connection, Some(16))? {
        message?;
        CHANGED.store(true, Ordering::Release);
        crate::window::wake_main_loop();
    }
    Ok(())
}

/// Listens for monitor changes on a background thread. Without Mutter nothing is reported.
pub(crate) fn watch() {
    let spawned = std::thread::Builder::new()
        .name("frame-monitors".into())
        .spawn(|| {
            if let Err(err) = listen() {
                tracing::debug!("monitor changes are not reported: {err}");
            }
        });
    if let Err(err) = spawned {
        tracing::warn!("could not watch for monitor changes: {err}");
    }
}

/// Returns `true` once after a change was reported.
pub(crate) fn take_change() -> bool {
    CHANGED.swap(false, Ordering::AcqRel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(keys: &[(&str, &str)]) -> BTreeMap<String, PathBuf> {
        keys.iter()
            .map(|&(k, p)| (k.to_string(), PathBuf::from(p)))
            .collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn an_absent_default_monitor_falls_back_to_all_monitors_and_back() {
        let saved = map(&[("DP-2", "a")]);
        let docked = desired_workers(&saved, "DP-2", &set(&["eDP-1", "DP-2"]));
        assert_eq!(docked, map(&[("DP-2", "a")]));
        let undocked = desired_workers(&saved, "DP-2", &set(&["eDP-1"]));
        assert_eq!(undocked, map(&[("default", "a")]));
        assert_eq!(desired_workers(&saved, "DP-2", &set(&[])), saved);
        let all = map(&[("default", "a")]);
        assert_eq!(desired_workers(&all, "DP-2", &set(&["eDP-1"])), all);
        assert_eq!(desired_workers(&all, "DP-2", &set(&["DP-2"])), saved);
    }

    #[test]
    fn absent_monitors_are_skipped_without_covering_the_others() {
        let saved = map(&[("eDP-1", "a"), ("DP-2", "b")]);
        for default in ["default", "DP-2"] {
            assert_eq!(
                desired_workers(&saved, default, &set(&["eDP-1"])),
                map(&[("eDP-1", "a")])
            );
        }
        let other = map(&[("DP-2", "b")]);
        assert!(desired_workers(&other, "default", &set(&["eDP-1"])).is_empty());
    }
}
