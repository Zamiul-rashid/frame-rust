//! Wayland connection and registry state for the Linux desktop host.
//!
//! [`WaylandState`] is the smithay-client-toolkit state holder every later protocol object
//! (windows, seats, fractional scale) hangs off. [`connect`] opens the display named by
//! `WAYLAND_DISPLAY` and runs the roundtrips that populate the output list.

use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::{delegate_output, delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_output;
use wayland_client::{Connection, EventQueue, QueueHandle};

use crate::{DesktopHostError, Result};

/// Dispatch state shared by all Wayland protocol handlers of the host.
pub(crate) struct WaylandState {
    registry_state: RegistryState,
    output_state: OutputState,
}

impl WaylandState {
    /// Returns the tracked `wl_output` / `xdg_output` state.
    pub(crate) fn output_state(&self) -> &OutputState {
        &self.output_state
    }
}

/// Connects to the compositor and performs the initial roundtrips.
///
/// Two roundtrips are needed after the registry listing: the first delivers each `wl_output`'s
/// events and creates its `xdg_output`, the second delivers the `xdg_output` events.
///
/// # Errors
///
/// Returns [`DesktopHostError::Wayland`] when there is no reachable Wayland display or a
/// roundtrip fails.
pub(crate) fn connect() -> Result<(Connection, EventQueue<WaylandState>, WaylandState)> {
    let conn = Connection::connect_to_env().map_err(|err| {
        DesktopHostError::Wayland(format!("cannot connect to the Wayland display: {err}"))
    })?;
    let (globals, mut queue) = registry_queue_init::<WaylandState>(&conn).map_err(|err| {
        DesktopHostError::Wayland(format!("cannot read the Wayland registry: {err}"))
    })?;
    let qh = queue.handle();
    let mut state = WaylandState {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
    };
    for _ in 0..2 {
        queue
            .roundtrip(&mut state)
            .map_err(|err| DesktopHostError::Wayland(format!("Wayland roundtrip failed: {err}")))?;
    }
    Ok((conn, queue, state))
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState];
}

delegate_output!(WaylandState);
delegate_registry!(WaylandState);
