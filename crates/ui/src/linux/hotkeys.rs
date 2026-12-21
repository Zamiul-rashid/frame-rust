//! Global shortcuts through the `org.freedesktop.portal.GlobalShortcuts` portal (GNOME 48+).
//! The desktop asks the user to confirm the bindings; the preferred triggers are
//! `Ctrl+Alt+P`, `Ctrl+Alt+M` and `Ctrl+Alt+N` as on Windows. Without the portal shortcuts are
//! unavailable and startup is not affected.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION_TOKEN: &str = "frame_rust";

static LOGGED_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Action triggered by a global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// `Ctrl+Alt+P`: Pause / Resume active wallpaper.
    TogglePause,
    /// `Ctrl+Alt+M`: Mute / Unmute global wallpaper audio.
    ToggleMute,
    /// `Ctrl+Alt+N`: Advance to next wallpaper in active playlist or library.
    NextWallpaper,
}

const BINDINGS: [(&str, &str, &str, HotkeyAction); 3] = [
    (
        "toggle-pause",
        "Pause or resume the wallpaper",
        "CTRL+ALT+p",
        HotkeyAction::TogglePause,
    ),
    (
        "toggle-mute",
        "Mute or unmute the wallpaper",
        "CTRL+ALT+m",
        HotkeyAction::ToggleMute,
    ),
    (
        "next-wallpaper",
        "Next wallpaper",
        "CTRL+ALT+n",
        HotkeyAction::NextWallpaper,
    ),
];

fn action_for(id: &str) -> Option<HotkeyAction> {
    BINDINGS.iter().find(|b| b.0 == id).map(|b| b.3)
}

/// The request object path the portal derives from our bus name and `handle_token`.
fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PATH}/request/{sender}/{token}")
}

type Queue = Arc<Mutex<VecDeque<HotkeyAction>>>;

/// What [`GlobalHotkeys`] shares with its thread.
#[derive(Default)]
struct Session {
    connection: Option<Connection>,
    dropped: bool,
}

/// RAII portal shortcut session; dropping it closes the connection, which ends the session.
pub struct GlobalHotkeys {
    session: Arc<Mutex<Session>>,
    queue: Queue,
}

impl GlobalHotkeys {
    /// Binds the default shortcuts on a background thread, which does all talking to the portal
    /// so that a stuck one never delays the caller. Fails only if no thread can be started; a
    /// desktop without the portal is logged once.
    pub fn register_default() -> Result<Self, String> {
        let session = Arc::new(Mutex::new(Session::default()));
        let queue = Queue::default();
        let worker_session = Arc::clone(&session);
        let worker_queue = Arc::clone(&queue);
        std::thread::Builder::new()
            .name("frame-hotkeys".into())
            .spawn(move || {
                if let Err(err) = serve(&worker_session, &worker_queue)
                    && !LOGGED_UNAVAILABLE.swap(true, Ordering::Relaxed)
                {
                    tracing::warn!("global shortcuts are unavailable on this desktop: {err}");
                }
            })
            .map_err(|e| format!("global shortcuts are unavailable: {e}"))?;
        Ok(Self { session, queue })
    }

    /// Drains the shortcut actions received since the last call.
    pub fn poll_actions(&mut self) -> Vec<HotkeyAction> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        session.dropped = true;
        // Ends the listener thread's message stream and the portal session.
        if let Some(connection) = session.connection.take() {
            let _ = connection.close();
        }
    }
}

/// Connects, checks for the portal and runs the session until the connection closes.
fn serve(session: &Mutex<Session>, queue: &Queue) -> zbus::Result<()> {
    let connection = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .build()?;
    {
        let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
        if session.dropped {
            return Ok(());
        }
        session.connection = Some(connection.clone());
    }
    // Lets the portal attribute the session to our desktop file; absent on older portals.
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    let _ = connection.call_method(
        Some(PORTAL),
        PATH,
        Some("org.freedesktop.host.portal.Registry"),
        "Register",
        &(crate::window::APP_ID, options),
    );
    // A plain call, which the method timeout covers; a caching proxy would not be.
    connection.call_method(
        Some(PORTAL),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(SHORTCUTS, "version"),
    )?;
    run_session(&connection, queue)
}

fn signals(connection: &Connection) -> zbus::Result<MessageIterator> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL)?
        .build();
    MessageIterator::for_match_rule(rule, connection, Some(64))
}

/// Waits for the `Response` signal of the request at `path` and returns its results.
fn response(stream: &mut MessageIterator, path: &str) -> zbus::Result<HashMap<String, OwnedValue>> {
    for message in stream {
        let message = message?;
        let header = message.header();
        if header.member().is_some_and(|m| m == "Response")
            && header.path().is_some_and(|p| p.as_str() == path)
        {
            let (code, results): (u32, HashMap<String, OwnedValue>) =
                message.body().deserialize()?;
            return if code == 0 {
                Ok(results)
            } else {
                Err(zbus::Error::Failure(format!(
                    "portal request refused ({code})"
                )))
            };
        }
    }
    Err(zbus::Error::Failure("bus connection closed".into()))
}

fn run_session(connection: &Connection, queue: &Queue) -> zbus::Result<()> {
    let unique = connection
        .unique_name()
        .map(|n| n.as_str().to_owned())
        .unwrap_or_default();
    let mut stream = signals(connection)?;

    let options = HashMap::from([
        ("handle_token", Value::from("frame_create")),
        ("session_handle_token", Value::from(SESSION_TOKEN)),
    ]);
    connection.call_method(
        Some(PORTAL),
        PATH,
        Some(SHORTCUTS),
        "CreateSession",
        &(options,),
    )?;
    let created = response(&mut stream, &request_path(&unique, "frame_create"))?;
    let session = created
        .get("session_handle")
        .and_then(|v| v.downcast_ref::<&str>().ok())
        .ok_or_else(|| zbus::Error::Failure("no session handle".into()))?;
    let session = OwnedObjectPath::from(ObjectPath::try_from(session.to_owned())?);

    let shortcuts: Vec<(&str, HashMap<&str, Value<'_>>)> = BINDINGS
        .iter()
        .map(|&(id, description, trigger, _)| {
            let data = HashMap::from([
                ("description", Value::from(description)),
                ("preferred_trigger", Value::from(trigger)),
            ]);
            (id, data)
        })
        .collect();
    let bind = HashMap::from([("handle_token", Value::from("frame_bind"))]);
    connection.call_method(
        Some(PORTAL),
        PATH,
        Some(SHORTCUTS),
        "BindShortcuts",
        &(&session, shortcuts, "", bind),
    )?;

    for message in stream {
        let message = message?;
        if message.header().member().is_none_or(|m| m != "Activated") {
            continue;
        }
        let (handle, id, _time, _options): (
            OwnedObjectPath,
            String,
            u64,
            HashMap<String, OwnedValue>,
        ) = message.body().deserialize()?;
        if handle == session
            && let Some(action) = action_for(&id)
        {
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(action);
            crate::window::wake_main_loop();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Registering is not tested here: it would open a dialog on a live desktop.
    #[test]
    fn maps_ids_and_derives_request_paths() {
        assert_eq!(action_for("toggle-mute"), Some(HotkeyAction::ToggleMute));
        assert_eq!(action_for("other"), None);
        assert_eq!(
            request_path(":1.42", "t"),
            "/org/freedesktop/portal/desktop/request/1_42/t"
        );
    }
}
