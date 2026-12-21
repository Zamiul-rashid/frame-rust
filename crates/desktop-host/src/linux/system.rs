//! Read-only system-bus watcher: logind `LockedHint`, UPower `OnBattery` and the
//! power-profiles-daemon `ActiveProfile`.
//!
//! The bus is `DBUS_SYSTEM_BUS_ADDRESS` or the standard socket. Every service is optional: a
//! missing bus, service or property reads as "not locked, not on battery, no power saver".
//! One thread per service re-reads its value when a `PropertiesChanged` or `NameOwnerChanged`
//! signal for it arrives, with a method timeout, so a stuck service never delays another and the
//! render loop only reads a cache.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use zbus::blocking::connection::Builder;
use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::signals::SystemState;
use super::threads::join_bounded;

/// Upper bound for one property read, including D-Bus activation of the service.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const LOGIN1: &str = "org.freedesktop.login1";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
/// `(bus name and interface, object path)` of the two power-profiles-daemon APIs.
const PROFILES: [(&str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
    ),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];

/// Cache shared with the watcher thread.
#[derive(Debug, Default)]
struct Cache {
    state: Mutex<SystemState>,
    changed: AtomicBool,
}

impl Cache {
    /// Applies one source's value, leaving the others alone.
    fn update(&self, apply: impl FnOnce(&mut SystemState)) {
        let mut current = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = *current;
        apply(&mut current);
        if *current != before {
            self.changed.store(true, Ordering::Release);
        }
    }
}

/// Watches session lock and power state; inert when the system bus is unreachable.
pub(crate) struct SystemWatch {
    cache: Arc<Cache>,
    connections: Vec<Connection>,
    worker: Option<JoinHandle<()>>,
}

impl SystemWatch {
    /// Starts watching. Never fails and never waits for a service.
    pub(crate) fn start() -> Self {
        let cache = Arc::new(Cache::default());
        match Self::spawn(Arc::clone(&cache)) {
            Ok((connections, worker)) => Self {
                cache,
                connections,
                worker: Some(worker),
            },
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "no system bus; lock and battery pausing rely on the shell only"
                );
                Self {
                    cache,
                    connections: Vec::new(),
                    worker: None,
                }
            }
        }
    }

    /// Starts one reader thread per source and the thread that wakes them on signals.
    fn spawn(cache: Arc<Cache>) -> zbus::Result<(Vec<Connection>, JoinHandle<()>)> {
        // Signals and method calls use separate connections, so a burst of signals can never
        // block the reply a reader is waiting for.
        let signals = Builder::system()?.method_timeout(CALL_TIMEOUT).build()?;
        let queries = Builder::system()?.method_timeout(CALL_TIMEOUT).build()?;
        let connections = vec![signals.clone(), queries.clone()];
        let wakers = Source::ALL.map(|source| {
            let (wake, woken) = channel();
            // Initial read.
            let _ = wake.send(());
            let queries = queries.clone();
            let cache = Arc::clone(&cache);
            let spawned = std::thread::Builder::new()
                .name("frame-system-read".to_owned())
                .spawn(move || read_on_wake(source, &woken, &queries, &cache));
            if let Err(err) = spawned {
                tracing::warn!(error = %err, "could not start a system state reader");
            }
            wake
        });
        let worker = std::thread::Builder::new()
            .name("frame-system-watch".to_owned())
            .spawn(move || {
                if let Err(err) = watch(&signals, &wakers) {
                    tracing::debug!(error = %err, "system bus watcher stopped");
                }
            })?;
        Ok((connections, worker))
    }

    /// Returns the cached state.
    pub(crate) fn state(&self) -> SystemState {
        *self
            .cache
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `true` while a change has not been taken yet.
    pub(crate) fn pending(&self) -> bool {
        self.cache.changed.load(Ordering::Acquire)
    }

    /// Returns `true` once after the state changed.
    pub(crate) fn take_changed(&self) -> bool {
        self.cache.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for SystemWatch {
    fn drop(&mut self) {
        for connection in self.connections.drain(..) {
            if let Err(err) = connection.close() {
                tracing::debug!(error = %err, "closing a system bus connection failed");
            }
        }
        if let Some(worker) = self.worker.take() {
            join_bounded(worker, "system bus signals");
        }
    }
}

/// One independently read value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Lock,
    Battery,
    Profile,
}

impl Source {
    const ALL: [Self; 3] = [Self::Lock, Self::Battery, Self::Profile];

    /// Bus names whose appearance or disappearance affects this value.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Lock => &[LOGIN1],
            Self::Battery => &[UPOWER],
            Self::Profile => &[PROFILES[0].0, PROFILES[1].0],
        }
    }

    /// Match-rule fragments selecting the objects that carry this value.
    fn paths(self) -> Vec<String> {
        match self {
            Self::Lock => vec!["path_namespace='/org/freedesktop/login1/session'".to_owned()],
            Self::Battery => vec![format!("path='{UPOWER_PATH}'")],
            Self::Profile => PROFILES.map(|(_, path)| format!("path='{path}'")).into(),
        }
    }

    /// Returns `true` if a `PropertiesChanged` on `path`, or a `NameOwnerChanged` for `name`,
    /// concerns this source.
    fn concerns(self, path: &str, name: Option<&str>) -> bool {
        if let Some(name) = name {
            return self.names().contains(&name);
        }
        match self {
            Self::Lock => path.starts_with("/org/freedesktop/login1/session/"),
            Self::Battery => path == UPOWER_PATH,
            Self::Profile => PROFILES.iter().any(|(_, p)| *p == path),
        }
    }
}

/// Re-reads `source` each time it is woken, until the watcher goes away.
fn read_on_wake(source: Source, woken: &Receiver<()>, queries: &Connection, cache: &Cache) {
    while woken.recv().is_ok() {
        while woken.try_recv().is_ok() {}
        let flag = |value: Option<OwnedValue>| value.and_then(|v| bool::try_from(v).ok());
        match source {
            Source::Lock => {
                let locked = flag(property(
                    queries,
                    LOGIN1,
                    &session_path(queries),
                    "org.freedesktop.login1.Session",
                    "LockedHint",
                )) == Some(true);
                cache.update(|state| state.session_locked = locked);
            }
            Source::Battery => {
                let on_battery =
                    flag(property(queries, UPOWER, UPOWER_PATH, UPOWER, "OnBattery")) == Some(true);
                cache.update(|state| state.on_battery = on_battery);
            }
            Source::Profile => {
                let profile = PROFILES.iter().find_map(|(name, path)| {
                    let value = property(queries, name, path, name, "ActiveProfile")?;
                    String::try_from(value).ok()
                });
                let saver = profile.as_deref() == Some("power-saver");
                cache.update(|state| state.power_saver = saver);
            }
        }
    }
}

/// Subscribes and wakes the reader of whichever source a signal concerns.
fn watch(signals: &Connection, wakers: &[Sender<()>; 3]) -> zbus::Result<()> {
    let messages = MessageIterator::from(signals);
    let bus = DBusProxy::builder(signals)
        .cache_properties(CacheProperties::No)
        .build()?;
    for source in Source::ALL {
        let changed = source.paths().into_iter().map(|path| {
            format!(
                "type='signal',interface='org.freedesktop.DBus.Properties',\
                 member='PropertiesChanged',{path}"
            )
        });
        let owners = source.names().iter().map(|name| {
            format!(
                "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',\
                 arg0='{name}'"
            )
        });
        for rule in changed.chain(owners) {
            bus.add_match_rule(rule.as_str().try_into()?)?;
        }
    }
    // A change between the initial reads and the subscription would otherwise be lost.
    for waker in wakers {
        let _ = waker.send(());
    }
    for message in messages {
        let message = message?;
        let header = message.header();
        if header.message_type() != Type::Signal {
            continue;
        }
        let path = header.path().map_or("", |p| p.as_str());
        let name = match header.member().map(|m| m.as_str()) {
            Some("PropertiesChanged") => None,
            Some("NameOwnerChanged") => {
                match message.body().deserialize::<(String, String, String)>() {
                    Ok((name, _, _)) => Some(name),
                    Err(_) => continue,
                }
            }
            _ => continue,
        };
        for (source, waker) in Source::ALL.into_iter().zip(wakers) {
            if source.concerns(path, name.as_deref()) {
                let _ = waker.send(());
            }
        }
    }
    Ok(())
}

/// Reads one property, `None` when the service, object or property is missing.
fn property(
    connection: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> Option<OwnedValue> {
    connection
        .call_method(
            Some(destination),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface, name),
        )
        .ok()?
        .body()
        .deserialize()
        .ok()
}

/// Finds the logind session whose `LockedHint` the desktop sets; see [`choose_session`].
fn session_path(connection: &Connection) -> String {
    let by_id = std::env::var("XDG_SESSION_ID").ok().and_then(|id| {
        let path = connection
            .call_method(
                Some(LOGIN1),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "GetSession",
                &(id,),
            )
            .ok()?
            .body()
            .deserialize::<OwnedObjectPath>()
            .ok()?;
        let kind = property(
            connection,
            LOGIN1,
            path.as_str(),
            "org.freedesktop.login1.Session",
            "Type",
        )
        .and_then(|value| String::try_from(value).ok());
        Some((path.to_string(), kind))
    });
    let display = || {
        let value = property(
            connection,
            LOGIN1,
            "/org/freedesktop/login1/user/self",
            "org.freedesktop.login1.User",
            "Display",
        )?;
        let (_, path) = <(String, OwnedObjectPath)>::try_from(value).ok()?;
        (path.as_str() != "/").then(|| path.to_string())
    };
    choose_session(by_id, display)
}

/// Picks the session: the one of `XDG_SESSION_ID` (`by_id`, with its `Type`) if it is graphical,
/// else the user's display session (a worker started by the user service manager is in no
/// session, and one started over SSH is in a `tty` session that never locks), else `by_id`,
/// else `session/auto`.
fn choose_session(
    by_id: Option<(String, Option<String>)>,
    display: impl FnOnce() -> Option<String>,
) -> String {
    let fallback = match by_id {
        Some((path, Some(kind))) if kind == "wayland" || kind == "x11" => return path,
        other => other.map(|(path, _)| path),
    };
    display()
        .or(fallback)
        .unwrap_or_else(|| "/org/freedesktop/login1/session/auto".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(watch: &SystemWatch, want: SystemState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while watch.state() != want && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(watch.state(), want);
    }

    #[test]
    fn signals_wake_only_their_source() {
        let session = "/org/freedesktop/login1/session/_1";
        for source in Source::ALL {
            assert_eq!(source.concerns(session, None), source == Source::Lock);
            assert_eq!(
                source.concerns(UPOWER_PATH, None),
                source == Source::Battery
            );
            assert_eq!(
                source.concerns("/org/freedesktop/DBus", Some(PROFILES[1].0)),
                source == Source::Profile
            );
        }
    }

    #[test]
    fn only_a_graphical_session_of_the_environment_wins() {
        let env = |kind: &str| Some(("/env".to_owned(), Some(kind.to_owned())));
        let display = || Some("/display".to_owned());
        assert_eq!(choose_session(env("wayland"), display), "/env");
        assert_eq!(choose_session(env("x11"), display), "/env");
        assert_eq!(choose_session(env("tty"), display), "/display");
        assert_eq!(choose_session(None, display), "/display");
        assert_eq!(choose_session(env("tty"), || None), "/env");
        assert_eq!(
            choose_session(None, || None),
            "/org/freedesktop/login1/session/auto"
        );
    }

    #[test]
    fn changes_are_reported_once() {
        let cache = Cache::default();
        cache.update(|_| {});
        assert!(!cache.changed.load(Ordering::Acquire));
        cache.update(|state| state.on_battery = true);
        assert!(cache.changed.swap(false, Ordering::AcqRel));
    }

    /// Manual check against `dbus-mock-system.py`, which toggles its values on request.
    #[test]
    #[ignore = "needs a private bus with dbus-mock-system.py (see linux/scripts/run-dbus-tests.sh)"]
    fn follows_lock_and_power_changes_of_the_mock() {
        let watch = SystemWatch::start();
        let set = |name: &str, on: bool| {
            Connection::system()
                .expect("bus")
                .call_method(
                    Some("local.FrameRustMockSystem"),
                    "/mock",
                    Some("local.FrameRustMockSystem"),
                    "Set",
                    &(name, on),
                )
                .expect("set mock value");
        };
        let mut want = SystemState::default();
        wait_for(&watch, want);
        set("locked", true);
        want.session_locked = true;
        wait_for(&watch, want);
        assert!(watch.take_changed());
        set("battery", true);
        want.on_battery = true;
        wait_for(&watch, want);
        set("saver", true);
        want.power_saver = true;
        wait_for(&watch, want);
        set("locked", false);
        want.session_locked = false;
        wait_for(&watch, want);
        let started = Instant::now();
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(2), "drop hung");
    }

    /// Manual check: with UPower never answering (`FRAME_MOCK_STUCK=1`), the lock still arrives.
    #[test]
    #[ignore = "needs a private bus with a stuck dbus-mock-system.py (see linux/scripts/run-dbus-tests.sh)"]
    fn a_stuck_service_does_not_delay_the_lock() {
        let watch = SystemWatch::start();
        let started = Instant::now();
        std::thread::sleep(Duration::from_millis(300));
        Connection::system()
            .expect("bus")
            .call_method(
                Some("local.FrameRustMockSystem"),
                "/mock",
                Some("local.FrameRustMockSystem"),
                "Set",
                &("locked", true),
            )
            .expect("set mock value");
        wait_for(
            &watch,
            SystemState {
                session_locked: true,
                ..SystemState::default()
            },
        );
        println!("locked seen after {:?}", started.elapsed());
        assert!(started.elapsed() < CALL_TIMEOUT, "lock waited for UPower");
        let started = Instant::now();
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(2), "drop hung");
    }

    /// Manual check: a bus without any of the services leaves everything neutral.
    #[test]
    #[ignore = "needs a private bus without system services (see linux/scripts/run-dbus-tests.sh)"]
    fn absent_services_are_neutral() {
        let watch = SystemWatch::start();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(watch.state(), SystemState::default());
        assert!(!watch.pending());
    }
}
