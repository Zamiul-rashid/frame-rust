//! Loopback HTTP/1.1 server for one wallpaper folder.
//!
//! WebKitGTK's media pipeline cannot play `<video>`/`<audio>` from a custom URI scheme, so Linux
//! serves assets over `http://w<id>.localhost:<port>/` with byte-range support, where `<id>` is
//! derived from the folder so that wallpapers never share an origin. Requests need the session
//! cookie set by an unguessable entry URL, and the `Host` header must be exactly that origin's
//! (which defeats DNS rebinding). Path traversal and symlinks leaving the root are refused.
//! Workers showing the same folder share the port (see `share`), so the origin survives hand-offs.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use sha2::{Digest, Sha256};

use super::context::{data_dir, private_dir};
use super::paths::find_in_root;
use super::share;
use super::store::{self, Store};
use crate::error::{Result, WebError};
use crate::protocol::{guess_mime_type, percent_decode};

/// Path prefix of the entry URL that exchanges the token for the cookie.
const AUTH_PREFIX: &str = "/__frame_auth/";
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 64;
const HEAD_DEADLINE: Duration = Duration::from_secs(10);

/// Returns the stable identifier of a wallpaper folder: `w` and 128 bits of the SHA-256 of its
/// canonical path, usable as a DNS label and a directory name.
pub(crate) fn wallpaper_id(canonical_root: &Path) -> String {
    let digest = Sha256::digest(canonical_root.as_os_str().as_encoded_bytes());
    digest
        .iter()
        .take(16)
        .fold(String::from("w"), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Serves one wallpaper folder on a loopback port until the last [`Arc`] is dropped.
pub(crate) struct AssetServer {
    id: String,
    host: String,
    port: u16,
    instance: String,
    token: String,
    /// Closing it wakes and ends the accept threads.
    stop: Option<UnixStream>,
    control: Option<PathBuf>,
    accept: Vec<JoinHandle<()>>,
    site_store: Option<Store>,
}

struct Site {
    root: PathBuf,
    /// Expected `Host` header.
    authority: String,
    port: u16,
    /// Names this worker in the cookie, so that any sharing worker can route a request to it.
    instance: String,
    token: String,
    /// Where the control sockets of the workers sharing the port live.
    peers: Option<PathBuf>,
    /// The page's `localStorage`, when it has one.
    store: Option<Store>,
}

impl AssetServer {
    /// Returns the running server for `root`, starting one if no view holds it yet.
    pub(crate) fn shared(root: &Path) -> Result<Arc<Self>> {
        static SERVERS: Mutex<Option<HashMap<PathBuf, Weak<AssetServer>>>> = Mutex::new(None);
        let root = fs::canonicalize(root).map_err(|_| WebError::EntryNotFound(root.into()))?;
        let mut guard = SERVERS.lock().unwrap_or_else(PoisonError::into_inner);
        let servers = guard.get_or_insert_with(HashMap::new);
        if let Some(server) = servers.get(&root).and_then(Weak::upgrade) {
            return Ok(server);
        }
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute());
        let store = Store::new(data_dir(&wallpaper_id(&root)));
        let server = Arc::new(Self::start(root.clone(), runtime.as_deref(), Some(store))?);
        servers.insert(root, Arc::downgrade(&server));
        Ok(server)
    }

    /// Serves `root`, sharing the port with other workers that use the same `runtime` directory.
    fn start(root: PathBuf, runtime: Option<&Path>, store: Option<Store>) -> Result<Self> {
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        let err = |e: io::Error| WebError::WebView(format!("cannot start the asset server: {e}"));
        let id = wallpaper_id(&root);
        let instance = format!(
            "{}-{}",
            std::process::id(),
            STARTED.fetch_add(1, Ordering::Relaxed)
        );
        let peers = runtime.map(|dir| dir.join("frame-rust").join("web").join(&id));
        // Held until this server can itself be joined, so that two starting workers agree.
        let lock = peers.as_deref().and_then(|dir| {
            private_dir(dir);
            let file = File::create(dir.join("lock")).ok()?;
            file.lock().ok()?;
            Some(file)
        });
        let joined = peers.as_deref().and_then(share::join);
        let (v4, v6) = match joined {
            Some(listeners) => listeners,
            None => listen(preferred_port(&id)).map_err(err)?,
        };
        let port = v4.local_addr().map_err(err)?.port();
        let name = format!("{id}.localhost");
        let host = if resolves_to_loopback(&name, v6.is_some()) {
            name
        } else {
            tracing::warn!(
                "`*.localhost` does not resolve to loopback; wallpapers are told apart by port only"
            );
            "127.0.0.1".to_string()
        };
        let token = random_token().map_err(err)?;
        let site_store = store.clone();
        let site = Arc::new(Site {
            root,
            authority: format!("{host}:{port}"),
            port,
            instance: instance.clone(),
            token: token.clone(),
            peers: peers.clone(),
            store,
        });
        let (stop, stopped) = UnixStream::pair().map_err(err)?;
        let mut server = Self {
            id,
            host,
            port,
            instance,
            token,
            stop: Some(stop),
            control: None,
            accept: Vec::new(),
            site_store,
        };
        let listeners = Arc::new([Some(v4), v6].into_iter().flatten().collect::<Vec<_>>());
        let active = Arc::new(AtomicUsize::new(0));
        for index in 0..listeners.len() {
            // Shared with other workers, so `accept` must not block after `poll`.
            listeners[index].set_nonblocking(true).map_err(err)?;
            let listeners = Arc::clone(&listeners);
            let site = Arc::clone(&site);
            let active = Arc::clone(&active);
            let stopped = stopped.try_clone().map_err(err)?;
            let thread = spawn_named("frame-web-assets", move || {
                let listener = &listeners[index];
                while wait_readable(listener.as_fd(), stopped.as_fd()) {
                    let Ok((stream, _)) = listener.accept() else {
                        continue;
                    };
                    let site = Arc::clone(&site);
                    handle(&active, move || serve(stream, &site));
                }
            })
            .map_err(err)?;
            server.accept.push(thread);
        }
        if let Some(dir) = peers {
            let path = share::socket_path(&dir, &server.instance);
            let bound = UnixListener::bind(&path).and_then(|control| {
                control.set_nonblocking(true)?;
                let stopped = stopped.try_clone()?;
                spawn_named("frame-web-share", move || {
                    while wait_readable(control.as_fd(), stopped.as_fd()) {
                        let Ok((stream, _)) = control.accept() else {
                            continue;
                        };
                        let listeners = Arc::clone(&listeners);
                        let site = Arc::clone(&site);
                        handle(&active, move || serve_peer(&stream, &listeners, &site));
                    }
                })
            });
            match bound {
                Ok(thread) => {
                    server.accept.push(thread);
                    server.control = Some(path);
                }
                Err(e) => tracing::warn!(
                    error = %e,
                    "cannot share this wallpaper's port; a second worker would not see its data"
                ),
            }
        }
        drop(lock);
        Ok(server)
    }

    /// Returns where the page's `localStorage` is kept.
    pub(super) fn store(&self) -> Option<&Store> {
        self.site_store.as_ref()
    }

    /// Returns the folder's [`wallpaper_id`].
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// Returns the origin every asset lives under, ending in `/`.
    pub(crate) fn origin(&self) -> String {
        format!("http://{}:{}/", self.host, self.port)
    }

    /// Returns the URL that authenticates the view and redirects to `entry`.
    pub(crate) fn entry_url(&self, entry: &str) -> String {
        format!(
            "http://{}:{}{AUTH_PREFIX}{}.{}/{}",
            self.host,
            self.port,
            self.instance,
            self.token,
            encode_path(entry)
        )
    }
}

impl Drop for AssetServer {
    fn drop(&mut self) {
        if let Some(path) = self.control.take() {
            let _ = fs::remove_file(path);
        }
        drop(self.stop.take());
        for thread in self.accept.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Binds the loopback listeners, on `preferred` unless another program holds it.
fn listen(preferred: u16) -> io::Result<(TcpListener, Option<TcpListener>)> {
    let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, preferred)).or_else(|err| {
        let message = format!(
            "port {preferred} of this web wallpaper is taken by another program ({err}); what the \
             page saved before is not visible in this run"
        );
        tracing::warn!("{message}");
        // `frame-tools` installs no log subscriber.
        eprintln!("Warning: {message}");
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
    })?;
    let port = v4.local_addr()?.port();
    let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
    Ok((v4, v6))
}

fn spawn_named(name: &str, run: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(run)
}

/// Sleeps until `socket` is readable; returns `false` once `stopped` is closed.
fn wait_readable(socket: BorrowedFd<'_>, stopped: BorrowedFd<'_>) -> bool {
    let mut fds = [
        PollFd::from_borrowed_fd(socket, PollFlags::IN),
        PollFd::from_borrowed_fd(stopped, PollFlags::IN),
    ];
    loop {
        match poll(&mut fds, None) {
            Ok(_) => return fds[1].revents().is_empty(),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => {
                tracing::warn!(error = %err, "the asset server stopped listening");
                return false;
            }
        }
    }
}

/// Runs `request` on its own thread, unless [`MAX_CONNECTIONS`] are already being served.
fn handle(active: &Arc<AtomicUsize>, request: impl FnOnce() -> io::Result<()> + Send + 'static) {
    if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
        active.fetch_sub(1, Ordering::AcqRel);
        return;
    }
    let counter = Arc::clone(active);
    let spawned = spawn_named("frame-web-request", move || {
        if let Err(err) = request() {
            tracing::debug!(error = %err, "asset request ended early");
        }
        counter.fetch_sub(1, Ordering::AcqRel);
    });
    if spawned.is_err() {
        active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answers a sharing worker: hands out the listeners, or takes over a connection meant for us.
fn serve_peer(control: &UnixStream, listeners: &[TcpListener], site: &Site) -> io::Result<()> {
    control.set_read_timeout(Some(share::PEER_TIMEOUT))?;
    let mut kind = [0u8];
    // Peeked, so that the descriptor travelling with the first byte is not lost.
    let peeked = rustix::net::recv(control, &mut kind, rustix::net::RecvFlags::PEEK)?;
    match (peeked.0, kind[0]) {
        (1.., share::JOIN) => {
            let fds: Vec<_> = listeners.iter().map(AsFd::as_fd).collect();
            share::send_with_fds(control, &[share::JOIN], &fds)
        }
        (1.., share::CONNECTION) => {
            let limit = 2 * MAX_HEAD_BYTES as u64;
            let (data, fds) = share::receive_with_fds(control, limit, true)?;
            match (fds.into_iter().next(), data.get(1..)) {
                (Some(fd), Some(head)) => respond_to(TcpStream::from(fd), head, site),
                _ => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

/// Returns `true` if every address of `name` is a loopback address the server listens on.
fn resolves_to_loopback(name: &str, has_v6: bool) -> bool {
    (name, 80)
        .to_socket_addrs()
        .is_ok_and(|addresses| all_served(addresses.map(|a| a.ip()), has_v6))
}

/// A browser may use any of `addresses`, so one that somebody else could be listening on (`::1`
/// without our IPv6 listener) rules the name out.
fn all_served(addresses: impl IntoIterator<Item = IpAddr>, has_v6: bool) -> bool {
    let mut any = false;
    for address in addresses {
        match address {
            IpAddr::V4(Ipv4Addr::LOCALHOST) => any = true,
            IpAddr::V6(Ipv6Addr::LOCALHOST) if has_v6 => any = true,
            _ => return false,
        }
    }
    any
}

/// Percent-encodes a relative path, keeping `/` separators.
fn encode_path(path: &str) -> String {
    let clean = path.replace('\\', "/");
    let clean = clean.trim_start_matches("./").trim_start_matches('/');
    let mut out = String::with_capacity(clean.len());
    for byte in clean.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Maps the folder identifier into `20000..32000`, below Linux's ephemeral ports.
fn preferred_port(id: &str) -> u16 {
    let hash = id
        .get(1..9)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .unwrap_or(0);
    20_000 + (hash % 12_000) as u16
}

/// Returns 192 random bits as hex.
pub(super) fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 24];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    }))
}

/// The parts of a request the server looks at.
struct Request<'a> {
    method: &'a str,
    path: &'a str,
    host: &'a str,
    cookie: &'a str,
    /// `Origin` and `Referer`, when sent.
    origin: Option<&'a str>,
    referer: Option<&'a str>,
    range: Option<&'a str>,
}

fn parse_request(head: &str) -> Option<Request<'_>> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?, first.next()?);
    let mut request = Request {
        method,
        path: target.split(['?', '#']).next()?,
        host: "",
        cookie: "",
        origin: None,
        referer: None,
        range: None,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            request.host = value;
        } else if name.eq_ignore_ascii_case("cookie") {
            request.cookie = value;
        } else if name.eq_ignore_ascii_case("origin") {
            request.origin = Some(value);
        } else if name.eq_ignore_ascii_case("referer") {
            request.referer = Some(value);
        } else if name.eq_ignore_ascii_case("range") {
            request.range = Some(value);
        }
    }
    Some(request)
}

/// The answer to a `Range` header for a file of `len` bytes.
#[derive(Debug, PartialEq, Eq)]
enum ByteRange {
    Whole,
    Part(u64, u64),
    Unsatisfiable,
}

/// Parses a single `bytes=a-b` range; anything else (including multiple ranges) is ignored.
fn byte_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some((start, end)) = header
        .and_then(|h| h.strip_prefix("bytes="))
        .and_then(|h| h.split_once('-'))
    else {
        return ByteRange::Whole;
    };
    let last = len.saturating_sub(1);
    let (start, end) = match (start.trim(), end.trim()) {
        ("", suffix) => match suffix.parse::<u64>() {
            Ok(0) => return ByteRange::Unsatisfiable,
            Ok(n) => (len.saturating_sub(n), last),
            Err(_) => return ByteRange::Whole,
        },
        (start, end) => {
            let Ok(start) = start.parse::<u64>() else {
                return ByteRange::Whole;
            };
            match end {
                "" => (start, last),
                end => match end.parse::<u64>() {
                    Ok(end) if end >= start => (start, end.min(last)),
                    _ => return ByteRange::Whole,
                },
            }
        }
    };
    if start >= len {
        ByteRange::Unsatisfiable
    } else {
        ByteRange::Part(start, end)
    }
}

/// Resolves a URL path to a readable file inside `root`, or the status to answer with.
fn resolve_asset(root: &Path, url_path: &str) -> std::result::Result<PathBuf, &'static str> {
    let decoded = percent_decode(url_path);
    let relative = match decoded.trim_start_matches('/') {
        "" => "index.html",
        other => other,
    };
    if relative.split(['/', '\\']).any(|part| part == "..") {
        return Err("403 Forbidden");
    }
    let path = find_in_root(root, relative).ok_or("404 Not Found")?;
    // `root` is canonical, so a resolved path outside it went through a symlink.
    let real = fs::canonicalize(path).map_err(|_| "404 Not Found")?;
    if !real.starts_with(root) {
        return Err("403 Forbidden");
    }
    if !real.is_file() {
        return Err("404 Not Found");
    }
    Ok(real)
}

fn respond(stream: &mut TcpStream, status: &str, extra: &str, length: u64) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )
}

/// Reads the request head; `None` if it is too long, too slow or cut short.
fn read_head(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    stream.set_read_timeout(Some(HEAD_DEADLINE))?;
    let started = Instant::now();
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut chunk)?;
        // The deadline covers the whole head, so a trickling client cannot keep its slot.
        if read == 0 || head.len() > MAX_HEAD_BYTES || started.elapsed() > HEAD_DEADLINE {
            return Ok(None);
        }
        head.extend_from_slice(&chunk[..read]);
    }
    Ok(Some(head))
}

/// Returns the worker a request is addressed to, from its entry URL or its cookie.
fn owner_of<'a>(request: &Request<'a>, port: u16) -> Option<&'a str> {
    let credential = request.path.strip_prefix(AUTH_PREFIX).or_else(|| {
        let name = format!("frame_token_{port}=");
        let mut cookies = request.cookie.split(';');
        cookies.find_map(|c| c.trim().strip_prefix(name.as_str()))
    })?;
    let (instance, _) = credential.split_once('.')?;
    // Becomes a file name.
    instance
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'-')
        .then_some(instance)
}

/// Serves an accepted connection, or passes it to the sharing worker it belongs to.
fn serve(mut stream: TcpStream, site: &Site) -> io::Result<()> {
    let Some(head) = read_head(&mut stream)? else {
        return Ok(());
    };
    let owner = parse_request(&String::from_utf8_lossy(&head))
        .and_then(|request| owner_of(&request, site.port).map(str::to_string));
    if let (Some(owner), Some(dir)) = (owner, site.peers.as_deref())
        && owner != site.instance
        && share::forward(dir, &owner, &stream, &head).is_ok()
    {
        return Ok(());
    }
    respond_to(stream, &head, site)
}

fn respond_to(mut stream: TcpStream, head: &[u8], site: &Site) -> io::Result<()> {
    let head = String::from_utf8_lossy(head);
    let Some(request) = parse_request(&head) else {
        return respond(&mut stream, "400 Bad Request", "", 0);
    };
    if !request.host.eq_ignore_ascii_case(&site.authority) {
        return respond(&mut stream, "403 Forbidden", "", 0);
    }
    // A page from anywhere else (for example after a redirect) gets nothing.
    let own = format!("http://{}", site.authority);
    let foreign = request.origin.is_some_and(|o| o != own)
        || request.referer.is_some_and(|r| {
            !r.strip_prefix(&own)
                .is_some_and(|rest| rest.starts_with('/'))
        });
    if foreign {
        return respond(&mut stream, "403 Forbidden", "", 0);
    }
    if !matches!(request.method, "GET" | "HEAD") {
        return respond(&mut stream, "405 Method Not Allowed", "", 0);
    }

    let credential = format!("{}.{}", site.instance, site.token);
    let cookie = format!("frame_token_{}={credential}", site.port);
    if let Some(rest) = request.path.strip_prefix(AUTH_PREFIX) {
        let Some(entry) = rest
            .strip_prefix(credential.as_str())
            .and_then(|r| r.strip_prefix('/'))
        else {
            return respond(&mut stream, "403 Forbidden", "", 0);
        };
        let headers = format!(
            "Location: /{}\r\nSet-Cookie: {cookie}; Path=/; HttpOnly; SameSite=Strict\r\n",
            entry.trim_start_matches('/')
        );
        return respond(&mut stream, "302 Found", &headers, 0);
    }
    if !request.cookie.split(';').any(|c| c.trim() == cookie) {
        return respond(&mut stream, "403 Forbidden", "", 0);
    }

    if let Some(store) = &site.store
        && request.path == store::URL_PATH
    {
        let json = store.json();
        let headers = "Content-Type: application/json\r\nCache-Control: no-store\r\n";
        respond(&mut stream, "200 OK", headers, json.len() as u64)?;
        return stream.write_all(json.as_bytes());
    }

    let path = match resolve_asset(&site.root, request.path) {
        Ok(path) => path,
        Err(status) => return respond(&mut stream, status, "", 0),
    };
    let mut file = File::open(&path)?;
    let len = file.metadata()?.len();
    let mut headers = format!(
        "Content-Type: {}\r\nAccept-Ranges: bytes\r\nCache-Control: no-cache\r\n",
        guess_mime_type(&path)
    );
    let (status, start, length) = match byte_range(request.range, len) {
        ByteRange::Whole => ("200 OK", 0, len),
        ByteRange::Part(start, end) => {
            let _ = write!(headers, "Content-Range: bytes {start}-{end}/{len}\r\n");
            ("206 Partial Content", start, end - start + 1)
        }
        ByteRange::Unsatisfiable => {
            let headers = format!("Content-Range: bytes */{len}\r\n");
            return respond(&mut stream, "416 Range Not Satisfiable", &headers, 0);
        }
    };
    respond(&mut stream, status, &headers, length)?;
    if request.method == "GET" {
        file.seek(SeekFrom::Start(start))?;
        io::copy(&mut file.take(length), &mut stream)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(server: &AssetServer, host: &str, path: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).expect("connect");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {host}:{}\r\n{headers}\r\n",
            server.port
        )
        .expect("send");
        let mut out = String::new();
        stream.read_to_string(&mut out).expect("read");
        out
    }

    #[test]
    fn serves_ranges_only_with_the_cookie_and_inside_the_root() {
        let base = std::env::temp_dir().join(format!("frame_web_server_{}", std::process::id()));
        let root = base.join("root");
        fs::create_dir_all(&root).expect("create root");
        fs::write(base.join("secret.txt"), "secret").expect("write secret");
        fs::write(root.join("a b.txt"), "0123456789").expect("write asset");
        std::os::unix::fs::symlink(base.join("secret.txt"), root.join("leak.txt")).expect("link");

        let server = AssetServer::shared(&root).expect("server");
        assert!(Arc::ptr_eq(
            &server,
            &AssetServer::shared(&root).expect("again")
        ));
        let cookie = cookie_of(&server);
        let fetch = |path: &str, headers: &str| send(&server, &server.host, path, headers);

        assert!(fetch("/a%20b.txt", "").starts_with("HTTP/1.1 403"));
        let part = fetch("/a%20b.txt", &format!("{cookie}Range: bytes=2-4\r\n"));
        assert!(part.starts_with("HTTP/1.1 206"), "{part}");
        assert!(part.contains("Content-Range: bytes 2-4/10"));
        assert!(part.ends_with("\r\n\r\n234"));
        assert!(fetch("/leak.txt", &cookie).starts_with("HTTP/1.1 403"));
        assert!(fetch("/%2e%2e/secret.txt", &cookie).starts_with("HTTP/1.1 403"));
        assert!(fetch("/none", &cookie).starts_with("HTTP/1.1 404"));
        assert!(fetch("/A%20B.TXT", &cookie).starts_with("HTTP/1.1 200"));
        assert!(fetch("/LEAK.TXT", &cookie).starts_with("HTTP/1.1 403"));
        for foreign in [
            "Origin: https://evil.example",
            "Referer: https://evil.example/a",
        ] {
            let headers = format!("{cookie}{foreign}\r\n");
            assert!(fetch("/a%20b.txt", &headers).starts_with("HTTP/1.1 403"));
        }

        let url = server.entry_url(r".\a b.txt");
        let path = url.strip_prefix(server.origin().trim_end_matches('/'));
        let auth = fetch(path.expect("same origin"), "");
        assert!(auth.starts_with("HTTP/1.1 302"), "{auth}");
        assert!(auth.contains("Location: /a%20b.txt\r\n"));

        for host in ["evil.example", "wother.localhost"] {
            assert!(send(&server, host, "/a%20b.txt", &cookie).starts_with("HTTP/1.1 403"));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_ipv6_loopback_we_do_not_own_rules_the_name_out() {
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(all_served([v4], false));
        assert!(all_served([v6, v4], true));
        assert!(!all_served([v6, v4], false), "::1 resolved, no v6 listener");
        assert!(!all_served([v6], false));
        assert!(!all_served(
            [v4, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))],
            true
        ));
        assert!(!all_served([], true));
    }

    #[test]
    fn workers_of_one_folder_share_the_port_but_not_the_token() {
        let base = std::env::temp_dir().join(format!("fws{}", std::process::id()));
        let root = base.join("root");
        fs::create_dir_all(&root).expect("create root");
        fs::write(root.join("a.txt"), "asset").expect("write asset");
        let store = Store::new(base.clone());
        let start =
            || AssetServer::start(root.clone(), Some(&base), Some(store.clone())).expect("server");

        let old = start();
        let new = start();
        assert_eq!(old.origin(), new.origin());
        assert_ne!(old.token, new.token);
        // Either process may accept; each request still reaches the worker it is meant for.
        for server in [&old, &new] {
            for _ in 0..20 {
                let reply = send(server, &server.host, "/a.txt", &cookie_of(server));
                assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
                assert!(reply.ends_with("asset"));
            }
        }
        let stolen = format!(
            "Cookie: frame_token_{}={}.{}\r\n",
            new.port, new.instance, old.token
        );
        assert!(send(&new, &new.host, "/a.txt", &stolen).starts_with("HTTP/1.1 403"));
        let items = send(&new, &new.host, store::URL_PATH, &cookie_of(&new));
        assert!(items.ends_with("\r\n\r\n{}"), "{items}");
        assert!(send(&new, &new.host, store::URL_PATH, "").starts_with("HTTP/1.1 403"));

        let origin = new.origin();
        drop(old);
        let reply = send(&new, &new.host, "/a.txt", &cookie_of(&new));
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let next = start();
        assert_eq!(next.origin(), origin);
        drop(new);
        drop(next);
        // A restart after everyone left gets the same port again.
        assert_eq!(start().origin(), origin);
        let _ = fs::remove_dir_all(&base);
    }

    fn cookie_of(server: &AssetServer) -> String {
        format!(
            "Cookie: frame_token_{}={}.{}\r\n",
            server.port, server.instance, server.token
        )
    }

    #[test]
    fn refuses_other_methods_and_stops_with_the_last_holder() {
        let root = std::env::temp_dir().join(format!("frame_web_stop_{}", std::process::id()));
        fs::create_dir_all(&root).expect("create root");
        let server = AssetServer::start(root.clone(), None, None).expect("server");
        let address = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
        let mut stream = TcpStream::connect(address).expect("connect");
        write!(
            stream,
            "POST / HTTP/1.1\r\nHost: {}:{}\r\n\r\n",
            server.host, server.port
        )
        .expect("send");
        let mut out = String::new();
        stream.read_to_string(&mut out).expect("read");
        assert!(out.starts_with("HTTP/1.1 405"), "{out}");
        assert!(!out.contains("Access-Control"));
        drop(server);
        assert!(TcpStream::connect(address).is_err(), "still listening");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn every_folder_gets_its_own_identifier() {
        let a = wallpaper_id(Path::new("/w/a"));
        assert_eq!(a, wallpaper_id(Path::new("/w/a")));
        assert_ne!(a, wallpaper_id(Path::new("/w/b")));
        assert_eq!(a.len(), 33);
        assert!(a.bytes().all(|b| b.is_ascii_alphanumeric()));
    }

    #[test]
    fn byte_ranges_follow_rfc_9110() {
        assert_eq!(byte_range(None, 10), ByteRange::Whole);
        assert_eq!(byte_range(Some("bytes=0-"), 10), ByteRange::Part(0, 9));
        assert_eq!(byte_range(Some("bytes=-3"), 10), ByteRange::Part(7, 9));
        assert_eq!(byte_range(Some("bytes=8-99"), 10), ByteRange::Part(8, 9));
        assert_eq!(byte_range(Some("bytes=10-"), 10), ByteRange::Unsatisfiable);
        assert_eq!(byte_range(Some("bytes=4-2"), 10), ByteRange::Whole);
        assert_eq!(byte_range(Some("bytes=0-1,3-4"), 10), ByteRange::Whole);
    }
}
