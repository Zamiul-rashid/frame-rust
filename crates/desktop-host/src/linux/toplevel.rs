//! Window state on layer-shell compositors through `zwlr_foreign_toplevel_manager_v1`.
//!
//! Each toplevel reports its outputs, `app_id` and the maximized / minimized / activated /
//! fullscreen states. The protocol carries no geometry, process id or workspace. It defines
//! `output_enter` / `output_leave` as visibility changes, but compositors are not known to send
//! them on a workspace switch, so a window on a hidden workspace cannot be told apart. Only the
//! activated window is therefore trusted: it pauses when fullscreen, and maximized windows never
//! pause here.

use std::collections::HashMap;

use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

use super::signals::{AppIdentity, FocusedWindow, MonitorWindows, ShellState};
use super::wayland::WaylandState;

/// Values of `zwlr_foreign_toplevel_handle_v1.state`.
const MAXIMIZED: u32 = 0;
const MINIMIZED: u32 = 1;
const ACTIVATED: u32 = 2;
const FULLSCREEN: u32 = 3;

/// One toplevel as last committed by `done`.
#[derive(Debug, Clone, Default)]
struct Toplevel {
    app_id: String,
    outputs: Vec<WlOutput>,
    states: Vec<u32>,
}

/// All foreign toplevels, filled by the event handlers.
#[derive(Debug, Default)]
pub(crate) struct Toplevels {
    /// `(pending, committed)` per handle.
    windows: HashMap<ObjectId, (Toplevel, Option<Toplevel>)>,
    changed: bool,
    /// Set once the manager global has been bound.
    pub(crate) available: bool,
}

impl Toplevels {
    /// Returns `true` once after a toplevel changed.
    pub(crate) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Returns `true` while a change has not been taken yet.
    pub(crate) fn pending(&self) -> bool {
        self.changed
    }

    /// Summarizes the toplevels, resolving outputs with `connector`.
    pub(crate) fn shell_state(
        &self,
        connector: impl Fn(&WlOutput) -> Option<String>,
    ) -> ShellState {
        let windows = self.windows.values().filter_map(|(_, done)| done.as_ref());
        summarize(windows.map(|window| {
            (
                window.app_id.as_str(),
                window.outputs.iter().filter_map(&connector).collect(),
                window.states.as_slice(),
            )
        }))
    }
}

/// Decodes the native-endian `uint` array of the `state` event.
fn parse_states(raw: &[u8]) -> Vec<u32> {
    let (words, _) = raw.as_chunks::<4>();
    words.iter().map(|w| u32::from_ne_bytes(*w)).collect()
}

/// Builds the shell state from `(app_id, connectors, states)` of every toplevel. Only the
/// activated one counts (see the module docs), and never as maximized.
fn summarize<'a>(windows: impl Iterator<Item = (&'a str, Vec<String>, &'a [u32])>) -> ShellState {
    let mut state = ShellState::default();
    for (app_id, connectors, states) in windows {
        if states.contains(&MINIMIZED) || !states.contains(&ACTIVATED) {
            continue;
        }
        let fullscreen = states.contains(&FULLSCREEN);
        let Some(connector) = connectors.into_iter().next() else {
            continue;
        };
        state.monitors = vec![MonitorWindows {
            connector: connector.clone(),
            fullscreen,
            maximized: false,
        }];
        state.focus = Some(FocusedWindow {
            connector,
            fullscreen,
            maximized: states.contains(&MAXIMIZED),
            covers: fullscreen,
            app: AppIdentity::AppId(app_id.to_owned()),
        });
    }
    state
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        _event: zwlr_foreign_toplevel_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        // New handles are tracked from their first event; `finished` leaves the last state.
    }

    event_created_child!(WaylandState, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        let toplevels = &mut state.toplevels;
        if matches!(event, Event::Closed) {
            toplevels.changed |= toplevels.windows.remove(&proxy.id()).is_some();
            proxy.destroy();
            return;
        }
        let (pending, done) = toplevels.windows.entry(proxy.id()).or_default();
        match event {
            Event::AppId { app_id } => pending.app_id = app_id,
            Event::OutputEnter { output } => pending.outputs.push(output),
            Event::OutputLeave { output } => pending.outputs.retain(|o| *o != output),
            Event::State { state } => pending.states = parse_states(&state),
            Event::Done => {
                *done = Some(pending.clone());
                toplevels.changed = true;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_native_endian_words() {
        let raw: Vec<u8> = [MAXIMIZED, ACTIVATED]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        assert_eq!(parse_states(&raw), [MAXIMIZED, ACTIVATED]);
    }

    #[test]
    fn only_the_activated_window_counts_and_maximized_never_pauses() {
        let names = |n: &str| vec![n.to_owned()];
        let state = summarize(
            [
                ("hidden", names("DP-1"), [FULLSCREEN].as_slice()),
                ("b", names("DP-2"), [MAXIMIZED, ACTIVATED].as_slice()),
                ("c", names("DP-1"), [ACTIVATED, MINIMIZED].as_slice()),
            ]
            .into_iter(),
        );
        assert_eq!(state.monitors.len(), 1);
        assert!(!state.monitors[0].fullscreen && !state.monitors[0].maximized);
        let focus = state.focus.expect("focus");
        assert_eq!(focus.app, AppIdentity::AppId("b".to_owned()));
        let fullscreen =
            summarize([("d", names("DP-1"), [FULLSCREEN, ACTIVATED].as_slice())].into_iter());
        assert!(fullscreen.monitors[0].fullscreen);
    }
}
