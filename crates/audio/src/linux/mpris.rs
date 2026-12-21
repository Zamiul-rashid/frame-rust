//! MPRIS media metadata monitor over the D-Bus session bus (`org.mpris.MediaPlayer2.*`,
//! MPRIS D-Bus Interface Specification 2.2).
//!
//! Players are tracked through `NameOwnerChanged`, `PropertiesChanged` and `Seeked`. Only the
//! position of the selected player is re-read, every 2 s while it plays, because MPRIS does not
//! signal position changes; in between it is extrapolated like the Windows SMTC monitor does.
//! Everything a player sends is treated as untrusted: strings are length-limited and stripped of
//! control characters. Album art is not read, as the shared snapshot carries none.
//!
//! A hung or flooding player cannot hold the monitor up: signals are merged per sender in a
//! mailbox that never blocks its reader, every call is short and skipped once a stop is asked
//! for, and a player that lets a call time out is left alone for a while.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{OwnedValue, Value};

use super::Signal;
use crate::media::{MediaMetadataSnapshot, MediaPlaybackState};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
/// Proxy that mirrors another player and would double every entry.
const PLAYERCTLD: &str = "org.mpris.MediaPlayer2.playerctld";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const MAX_PLAYERS: usize = 32;
const MAX_TEXT: usize = 512;
/// Publish period while playing (the Windows cadence).
const PLAYING_TICK: Duration = Duration::from_millis(300);
const IDLE_TICK: Duration = Duration::from_millis(750);
const POSITION_REFRESH: Duration = Duration::from_secs(2);
/// Upper bound on one D-Bus call, and so on how long `stop` can take.
const CALL_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a player is left alone after a call to it timed out; doubles up to [`MAX_QUIET`].
const QUIET: Duration = Duration::from_secs(5);
const MAX_QUIET: Duration = Duration::from_secs(60);
/// Pause between two bursts of signals, which bounds how often a flood is looked at.
const BURST_GAP: Duration = Duration::from_millis(50);
/// Most senders whose signals are kept between two looks at the mailbox.
const MAX_PENDING: usize = 128;
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Default)]
struct SharedMediaState {
    snapshot: MediaMetadataSnapshot,
    sampled_at: Option<Instant>,
}

struct Shared {
    signal: Arc<Signal>,
    revision: AtomicU64,
    timeline_revision: AtomicU64,
    state: Mutex<SharedMediaState>,
    mailbox: Mutex<Mailbox>,
    /// Signalled on new mail and on stop.
    mail: Condvar,
}

impl Shared {
    fn mailbox(&self) -> MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Background MPRIS monitor with revision-gated snapshots and timeline tracking. The name
/// matches the Windows SMTC type.
pub struct SmtcMediaMonitor {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SmtcMediaMonitor {
    /// Starts monitoring the session bus on a background thread. Never fails: without a session
    /// bus no media session is reported.
    #[must_use]
    pub fn start() -> Self {
        Self::start_on(None)
    }

    /// Starts on an explicit bus address (tests use a private bus).
    fn start_on(address: Option<String>) -> Self {
        let shared = Arc::new(Shared {
            signal: Signal::new(),
            revision: AtomicU64::new(0),
            timeline_revision: AtomicU64::new(0),
            state: Mutex::new(SharedMediaState::default()),
            mailbox: Mutex::new(Mailbox::default()),
            mail: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("frame-mpris-media".to_string())
            .spawn(move || worker_thread(&worker, address.as_deref()))
            .ok();
        Self { shared, thread }
    }

    /// Returns a snapshot only when metadata or playback state changed since `last_rev`.
    #[must_use]
    pub fn snapshot_if_changed(&self, last_rev: &mut u64) -> Option<MediaMetadataSnapshot> {
        let current = self.shared.revision.load(Ordering::Acquire);
        if current == *last_rev {
            return None;
        }
        *last_rev = current;
        Some(self.latest())
    }

    /// Returns `(position_sec, duration_sec)` when the timeline updated since `last_rev`.
    #[must_use]
    pub fn timeline_if_changed(&self, last_rev: &mut u64) -> Option<(f64, f64)> {
        let current = self.shared.timeline_revision.load(Ordering::Acquire);
        if current == *last_rev {
            return None;
        }
        *last_rev = current;
        let snapshot = self.latest();
        Some((snapshot.position_sec, snapshot.duration_sec))
    }

    /// Returns the latest snapshot, with `position_sec` extrapolated forward while playing.
    #[must_use]
    pub fn latest(&self) -> MediaMetadataSnapshot {
        let guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut snapshot = guard.snapshot.clone();
        if snapshot.state == MediaPlaybackState::Playing
            && let Some(at) = guard.sampled_at
        {
            snapshot.position_sec = extrapolate_position(
                snapshot.position_sec,
                snapshot.duration_sec,
                at.elapsed().as_secs_f64(),
            );
        }
        snapshot
    }

    /// Stops the monitor thread and waits for it.
    pub fn stop(&mut self) {
        self.shared.signal.request_stop();
        {
            // Notifying under the lock cannot slip between the worker's check and its wait.
            let _mailbox = self.shared.mailbox();
            self.shared.mail.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SmtcMediaMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn extrapolate_position(base: f64, duration: f64, elapsed: f64) -> f64 {
    let position = (base + elapsed.max(0.0)).max(0.0);
    if duration > 0.0 {
        position.min(duration)
    } else {
        position
    }
}

/// Signals received from one sender and not yet handled.
#[derive(Default)]
struct Pending {
    /// The newest value of each changed property that is used.
    changed: HashMap<String, OwnedValue>,
    invalidated: bool,
    seeked_us: Option<i64>,
}

/// What the reader thread leaves for the worker. Merging by name and sender keeps it small
/// however fast signals arrive.
#[derive(Default)]
struct Mailbox {
    /// Newest owner of each player name that changed; empty when the name was released.
    owners: HashMap<String, String>,
    senders: HashMap<String, Pending>,
    closed: bool,
}

impl Mailbox {
    fn is_empty(&self) -> bool {
        self.owners.is_empty() && self.senders.is_empty() && !self.closed
    }

    fn owner(&mut self, name: String, owner: String) {
        if is_player_name(&name)
            && (self.owners.len() < MAX_PENDING || self.owners.contains_key(&name))
        {
            self.owners.insert(name, owner);
        }
    }

    fn sender(&mut self, sender: String) -> Option<&mut Pending> {
        if self.senders.len() >= MAX_PENDING && !self.senders.contains_key(&sender) {
            return None;
        }
        Some(self.senders.entry(sender).or_default())
    }
}

/// Track fields taken from the `Metadata` property.
#[derive(Debug, Clone, Default, PartialEq)]
struct Track {
    id: String,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    duration_sec: f64,
}

#[derive(Debug, Clone)]
struct Player {
    name: String,
    owner: String,
    state: MediaPlaybackState,
    track: Track,
    position_sec: f64,
    position_at: Instant,
    rate: f64,
    /// Order of the last state or track change; larger is more recent.
    activity: u64,
    /// No calls are made before this time.
    quiet_until: Option<Instant>,
    quiet: Duration,
    /// A read of all properties is owed.
    stale: bool,
}

impl Player {
    fn new(name: String, owner: String) -> Self {
        Self {
            name,
            owner,
            state: MediaPlaybackState::Stopped,
            track: Track::default(),
            position_sec: 0.0,
            position_at: Instant::now(),
            rate: 1.0,
            activity: 0,
            quiet_until: None,
            quiet: QUIET,
            stale: false,
        }
    }

    fn position_now(&self) -> f64 {
        let elapsed = if self.state == MediaPlaybackState::Playing {
            self.position_at.elapsed().as_secs_f64() * self.rate
        } else {
            0.0
        };
        extrapolate_position(self.position_sec, self.track.duration_sec, elapsed)
    }

    fn reachable(&self) -> bool {
        self.quiet_until.is_none_or(|until| Instant::now() >= until)
    }

    /// Records the outcome of a call to this player.
    fn called<T>(&mut self, result: &zbus::Result<T>) {
        match result {
            Err(zbus::Error::InputOutput(e)) if e.kind() == std::io::ErrorKind::TimedOut => {
                tracing::debug!(player = %self.name, "MPRIS player did not answer");
                self.quiet_until = Some(Instant::now() + self.quiet);
                self.quiet = (self.quiet * 2).min(MAX_QUIET);
            }
            Ok(_) => {
                self.quiet_until = None;
                self.quiet = QUIET;
            }
            Err(_) => {}
        }
    }

    fn set_position(&mut self, micros: i64) {
        self.position_sec = micros.max(0) as f64 / 1e6;
        self.position_at = Instant::now();
    }

    /// Applies changed `org.mpris.MediaPlayer2.Player` properties; returns `true` when the state
    /// or track changed, so the position must be read again.
    fn apply(&mut self, changed: &HashMap<String, OwnedValue>, activity: u64) -> bool {
        let mut moved = false;
        if let Some(rate) = changed.get("Rate").and_then(|v| as_f64(v))
            && rate.is_finite()
        {
            self.position_sec = self.position_now();
            self.position_at = Instant::now();
            self.rate = rate.clamp(0.0, 16.0);
        }
        if let Some(status) = changed.get("PlaybackStatus").and_then(|v| as_str(v)) {
            let state = parse_status(status);
            if state != self.state {
                self.position_sec = self.position_now();
                self.position_at = Instant::now();
                self.state = state;
                moved = true;
            }
        }
        if let Some(Value::Dict(dict)) = changed.get("Metadata").map(|v| &**v) {
            let map: HashMap<String, Value<'_>> = dict
                .iter()
                .filter_map(|(k, v)| Some((as_str(k)?.to_string(), v.try_clone().ok()?)))
                .collect();
            let track = parse_track(&map);
            if track.id != self.track.id || track.title != self.track.title {
                self.position_sec = 0.0;
                self.position_at = Instant::now();
                moved = true;
            }
            self.track = track;
        }
        if let Some(position) = changed.get("Position").and_then(|v| as_i64(v)) {
            self.set_position(position);
        }
        if moved {
            self.activity = activity;
        }
        moved
    }
}

fn unwrap_variant<'a>(value: &'a Value<'a>) -> &'a Value<'a> {
    match value {
        Value::Value(inner) => unwrap_variant(inner),
        other => other,
    }
}

fn as_str<'a>(value: &'a Value<'a>) -> Option<&'a str> {
    match unwrap_variant(value) {
        Value::Str(s) => Some(s.as_str()),
        Value::ObjectPath(p) => Some(p.as_str()),
        _ => None,
    }
}

fn as_i64(value: &Value<'_>) -> Option<i64> {
    match unwrap_variant(value) {
        Value::I64(v) => Some(*v),
        Value::U64(v) => i64::try_from(*v).ok(),
        Value::I32(v) => Some(i64::from(*v)),
        Value::U32(v) => Some(i64::from(*v)),
        _ => None,
    }
}

fn as_f64(value: &Value<'_>) -> Option<f64> {
    match unwrap_variant(value) {
        Value::F64(v) => Some(*v),
        _ => None,
    }
}

/// Length-limits an untrusted string and drops control characters.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Reads a string or string-array metadata field, joining array entries with ", ".
fn text_field(map: &HashMap<String, Value<'_>>, key: &str) -> String {
    let Some(value) = map.get(key) else {
        return String::new();
    };
    match unwrap_variant(value) {
        Value::Array(items) => {
            let parts: Vec<&str> = items.iter().take(16).filter_map(as_str).collect();
            clean(&parts.join(", "))
        }
        other => as_str(other).map(clean).unwrap_or_default(),
    }
}

fn parse_track(map: &HashMap<String, Value<'_>>) -> Track {
    Track {
        id: text_field(map, "mpris:trackid"),
        title: text_field(map, "xesam:title"),
        artist: text_field(map, "xesam:artist"),
        album: text_field(map, "xesam:album"),
        album_artist: text_field(map, "xesam:albumArtist"),
        duration_sec: map
            .get("mpris:length")
            .and_then(as_i64)
            .map_or(0.0, |us| us.max(0) as f64 / 1e6),
    }
}

fn parse_status(status: &str) -> MediaPlaybackState {
    match status {
        "Playing" => MediaPlaybackState::Playing,
        "Paused" => MediaPlaybackState::Paused,
        _ => MediaPlaybackState::Stopped,
    }
}

/// Picks the player to report: playing beats paused beats stopped; among equals the currently
/// selected one stays, otherwise the most recently active one wins.
fn select<'a>(players: &'a [Player], current: Option<&str>) -> Option<&'a Player> {
    players.iter().max_by_key(|p| {
        let rank = match p.state {
            MediaPlaybackState::Playing => 2,
            MediaPlaybackState::Paused => 1,
            MediaPlaybackState::Stopped => 0,
        };
        (rank, current == Some(p.name.as_str()), p.activity)
    })
}

fn snapshot_of(player: Option<&Player>) -> MediaMetadataSnapshot {
    let Some(player) = player else {
        return MediaMetadataSnapshot::default();
    };
    MediaMetadataSnapshot {
        title: player.track.title.clone(),
        artist: player.track.artist.clone(),
        sub_title: String::new(),
        album_title: player.track.album.clone(),
        album_artist: player.track.album_artist.clone(),
        state: player.state,
        position_sec: player.position_now(),
        duration_sec: player.track.duration_sec,
    }
}

fn worker_thread(shared: &Arc<Shared>, address: Option<&str>) {
    let mut backoff = Duration::from_secs(1);
    let mut published = None;
    while !shared.signal.stopped() {
        match session(shared, address, &mut published) {
            Ok(()) => backoff = Duration::from_secs(1),
            Err(error) => {
                tracing::debug!(%error, "MPRIS session bus unavailable");
                publish(shared, MediaMetadataSnapshot::default(), &mut published);
                shared.signal.wait(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Stores `snapshot` and bumps the revisions with the Windows monitor's rules.
fn publish(
    shared: &Shared,
    snapshot: MediaMetadataSnapshot,
    last: &mut Option<MediaMetadataSnapshot>,
) {
    let meta = last
        .as_ref()
        .is_none_or(|l| snapshot.metadata_or_state_differs(l));
    let timeline = snapshot.state == MediaPlaybackState::Playing
        || last.as_ref().is_none_or(|l| {
            (snapshot.position_sec - l.position_sec).abs() >= 0.05
                || (snapshot.duration_sec - l.duration_sec).abs() >= 0.05
        });
    if !(meta || timeline) {
        return;
    }
    *last = Some(snapshot.clone());
    {
        let mut guard = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.snapshot = snapshot;
        guard.sampled_at = Some(Instant::now());
    }
    if meta {
        shared.revision.fetch_add(1, Ordering::Release);
    }
    if timeline {
        shared.timeline_revision.fetch_add(1, Ordering::Release);
    }
}

fn call<B, R>(
    conn: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde_body::Body,
    R: serde_body::Reply,
{
    conn.call_method(Some(destination), path, Some(interface), method, body)?
        .body()
        .deserialize()
}

/// Trait aliases for D-Bus message bodies, so `serde` need not be a direct dependency.
mod serde_body {
    use zbus::zvariant::{DynamicDeserialize, DynamicType};

    pub(super) trait Body: zbus::export::serde::Serialize + DynamicType {}
    impl<T: zbus::export::serde::Serialize + DynamicType> Body for T {}
    pub(super) trait Reply: for<'d> DynamicDeserialize<'d> {}
    impl<T: for<'d> DynamicDeserialize<'d>> Reply for T {}
}

/// Reads every `Player` property of `player`, including the position, unless a stop was asked
/// for or the player is being left alone.
fn read_player(signal: &Signal, conn: &Connection, player: &mut Player, activity: u64) {
    player.stale = true;
    if signal.stopped() || !player.reachable() {
        return;
    }
    player.stale = false;
    let all: zbus::Result<HashMap<String, OwnedValue>> =
        call(conn, &player.owner, PATH, PROPERTIES, "GetAll", &(PLAYER,));
    player.called(&all);
    // Read it again once the player is no longer left alone.
    player.stale = !player.reachable();
    match all {
        Ok(all) => {
            player.apply(&all, activity);
        }
        Err(error) => tracing::debug!(player = %player.name, %error, "MPRIS GetAll failed"),
    }
}

fn read_position(signal: &Signal, conn: &Connection, player: &mut Player) {
    if signal.stopped() || !player.reachable() {
        return;
    }
    let reply: zbus::Result<OwnedValue> = call(
        conn,
        &player.owner,
        PATH,
        PROPERTIES,
        "Get",
        &(PLAYER, "Position"),
    );
    player.called(&reply);
    if let Some(position) = reply.ok().and_then(|v| as_i64(&v)) {
        player.set_position(position);
    }
}

/// Files matching signals in the mailbox until the connection closes. Never blocks on the worker,
/// so method replies keep flowing during a flood.
fn read_signals(messages: MessageIterator, shared: &Shared) {
    for message in messages {
        let Ok(message) = message else {
            break;
        };
        if message.message_type() != Type::Signal {
            continue;
        }
        let header = message.header();
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let member = header.member().map(|m| m.as_str()).unwrap_or_default();
        let body = message.body();
        match member {
            "NameOwnerChanged" if sender == DBUS => {
                if let Ok((name, _, owner)) = body.deserialize::<(String, String, String)>() {
                    shared.mailbox().owner(name, owner);
                }
            }
            "PropertiesChanged" => {
                if let Ok((interface, mut changed, invalidated)) =
                    body.deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                    && interface == PLAYER
                {
                    changed.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "Rate" | "PlaybackStatus" | "Metadata" | "Position"
                        )
                    });
                    if let Some(pending) = shared.mailbox().sender(sender) {
                        pending.changed.extend(changed);
                        pending.invalidated |= !invalidated.is_empty();
                    }
                }
            }
            "Seeked" => {
                if let Ok(position) = body.deserialize::<i64>()
                    && let Some(pending) = shared.mailbox().sender(sender)
                {
                    pending.seeked_us = Some(position);
                }
            }
            _ => continue,
        }
        shared.mail.notify_all();
    }
    shared.mailbox().closed = true;
    shared.mail.notify_all();
}

fn session(
    shared: &Arc<Shared>,
    address: Option<&str>,
    published: &mut Option<MediaMetadataSnapshot>,
) -> Result<(), String> {
    let builder = match address {
        Some(address) => Builder::address(address),
        None => Builder::session(),
    };
    let conn = builder
        .and_then(|b| b.method_timeout(CALL_TIMEOUT).max_queued(256).build())
        .map_err(|e| e.to_string())?;
    *shared.mailbox() = Mailbox::default();
    // Subscribe before listing names so nothing is missed in between.
    let messages = MessageIterator::from(&conn);
    let reader_shared = Arc::clone(shared);
    let reader = thread::Builder::new()
        .name("frame-mpris-signals".to_string())
        .spawn(move || read_signals(messages, &reader_shared))
        .map_err(|e| e.to_string())?;

    let result = watch(shared, &conn, published);

    // Closing the socket ends the reader.
    let _ = conn.close();
    let _ = reader.join();
    result
}

fn watch(
    shared: &Shared,
    conn: &Connection,
    published: &mut Option<MediaMetadataSnapshot>,
) -> Result<(), String> {
    let signal = &shared.signal;
    for rule in [
        format!(
            "type='signal',sender='{DBUS}',member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'"
        ),
        format!("type='signal',path='{PATH}',interface='{PROPERTIES}',member='PropertiesChanged'"),
        format!("type='signal',path='{PATH}',interface='{PLAYER}',member='Seeked'"),
    ] {
        conn.call_method(Some(DBUS), DBUS_PATH, Some(DBUS), "AddMatch", &(rule,))
            .map_err(|e| e.to_string())?;
    }

    let mut players: Vec<Player> = Vec::new();
    let mut activity = 0_u64;
    let names: Vec<String> =
        call(conn, DBUS, DBUS_PATH, DBUS, "ListNames", &()).map_err(|e| e.to_string())?;
    for name in names.into_iter().filter(|n| is_player_name(n)) {
        if players.len() >= MAX_PLAYERS || signal.stopped() {
            break;
        }
        let owner: zbus::Result<String> = call(
            conn,
            DBUS,
            DBUS_PATH,
            DBUS,
            "GetNameOwner",
            &(name.as_str(),),
        );
        if let Ok(owner) = owner {
            activity += 1;
            let mut player = Player::new(name, owner);
            read_player(signal, conn, &mut player, activity);
            players.push(player);
            // A hung player further down the list must not hold this one back.
            publish(shared, snapshot_of(select(&players, None)), published);
        }
    }

    let mut selected: Option<String> = None;
    let mut position_read = Instant::now();
    while !signal.stopped() {
        let chosen = select(&players, selected.as_deref()).map(|p| p.name.clone());
        let switched = chosen != selected;
        selected = chosen;
        let current = players
            .iter_mut()
            .find(|p| Some(&p.name) == selected.as_ref());
        let playing = current
            .as_ref()
            .is_some_and(|p| p.state == MediaPlaybackState::Playing);
        if let Some(player) = current {
            if switched || (playing && position_read.elapsed() >= POSITION_REFRESH) {
                position_read = Instant::now();
                read_position(signal, conn, player);
            }
            publish(shared, snapshot_of(Some(player)), published);
        } else {
            publish(shared, snapshot_of(None), published);
        }

        let tick = if playing { PLAYING_TICK } else { IDLE_TICK };
        let mail = {
            let mailbox = shared.mailbox();
            let mut mailbox = shared
                .mail
                .wait_timeout_while(mailbox, tick, |m| m.is_empty() && !signal.stopped())
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            std::mem::take(&mut *mailbox)
        };
        if mail.closed {
            return Err("session bus connection closed".into());
        }
        let busy = !mail.is_empty();

        for (name, owner) in mail.owners {
            activity += 1;
            players.retain(|p| p.name != name);
            if !owner.is_empty() && players.len() < MAX_PLAYERS {
                let mut player = Player::new(name, owner);
                read_player(signal, conn, &mut player, activity);
                players.push(player);
            }
        }
        for (sender, pending) in mail.senders {
            for player in players.iter_mut().filter(|p| p.owner == sender) {
                activity += 1;
                player.stale |= pending.invalidated;
                let moved = player.apply(&pending.changed, activity);
                if let Some(position) = pending.seeked_us {
                    player.set_position(position);
                } else if moved && !player.stale {
                    read_position(signal, conn, player);
                }
            }
        }
        // One read per player however many invalidations arrived, also those owed from before.
        for player in &mut players {
            if player.stale {
                read_player(signal, conn, player, activity);
            }
        }
        if busy {
            signal.wait(BURST_GAP);
        }
    }
    Ok(())
}

fn is_player_name(name: &str) -> bool {
    name.starts_with(PREFIX) && name != PLAYERCTLD
}

#[cfg(test)]
mod tests;
