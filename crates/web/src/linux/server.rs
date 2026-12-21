//! Loopback HTTP/1.1 server for one wallpaper folder.
//!
//! WebKitGTK's media pipeline cannot play `<video>`/`<audio>` from a custom URI scheme, so Linux
//! serves assets over `http://w<id>.localhost:<port>/` with byte-range support, where `<id>` is
//! derived from the folder so that wallpapers never share an origin. Requests need the session
//! cookie set by an unguessable entry URL, and the `Host` header must be exactly that origin's
//! (which defeats DNS rebinding). Path traversal and symlinks leaving the root are refused.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::paths::find_in_root;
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
    token: String,
    stop: Arc<AtomicBool>,
    accept: Vec<(SocketAddr, JoinHandle<()>)>,
}

struct Site {
    root: PathBuf,
    /// Expected `Host` header.
    authority: String,
    port: u16,
    token: String,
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
        let server = Arc::new(Self::start(root.clone())?);
        servers.insert(root, Arc::downgrade(&server));
        Ok(server)
    }

    fn start(root: PathBuf) -> Result<Self> {
        let err = |e: io::Error| WebError::WebView(format!("cannot start the asset server: {e}"));
        let id = wallpaper_id(&root);
        // A port derived from the folder keeps the page origin, and so `localStorage`, stable.
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, preferred_port(&id)))
            .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
            .map_err(err)?;
        let port = v4.local_addr().map_err(err)?.port();
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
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
        let site = Arc::new(Site {
            root,
            authority: format!("{host}:{port}"),
            port,
            token: token.clone(),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let mut server = Self {
            id,
            host,
            port,
            token,
            stop,
            accept: Vec::new(),
        };
        for listener in [Some(v4), v6].into_iter().flatten() {
            let address = listener.local_addr().map_err(err)?;
            let site = Arc::clone(&site);
            let stopping = Arc::clone(&server.stop);
            let thread = std::thread::Builder::new()
                .name("frame-web-assets".to_string())
                .spawn(move || accept_loop(&listener, &site, &stopping))
                .map_err(err)?;
            server.accept.push((address, thread));
        }
        Ok(server)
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
            "http://{}:{}{AUTH_PREFIX}{}/{}",
            self.host,
            self.port,
            self.token,
            encode_path(entry)
        )
    }
}

impl Drop for AssetServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for (address, thread) in self.accept.drain(..) {
            // Wakes the blocking `accept`.
            if TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok() {
                let _ = thread.join();
            }
        }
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

fn accept_loop(listener: &TcpListener, site: &Arc<Site>, stop: &AtomicBool) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = stream else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let site = Arc::clone(site);
        let counter = Arc::clone(&active);
        let spawned = std::thread::Builder::new()
            .name("frame-web-request".to_string())
            .spawn(move || {
                if let Err(err) = serve(stream, &site) {
                    tracing::debug!(error = %err, "asset request ended early");
                }
                counter.fetch_sub(1, Ordering::AcqRel);
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::AcqRel);
        }
    }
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

/// Maps the folder identifier into `40000..60000`.
fn preferred_port(id: &str) -> u16 {
    let hash = id
        .get(1..9)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .unwrap_or(0);
    40_000 + (hash % 20_000) as u16
}

/// Returns 192 random bits as hex.
fn random_token() -> io::Result<String> {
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

fn serve(mut stream: TcpStream, site: &Site) -> io::Result<()> {
    stream.set_read_timeout(Some(HEAD_DEADLINE))?;
    let started = Instant::now();
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut chunk)?;
        // The deadline covers the whole head, so a trickling client cannot keep its slot.
        if read == 0 || head.len() > MAX_HEAD_BYTES || started.elapsed() > HEAD_DEADLINE {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&head);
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

    let cookie = format!("frame_token_{}={}", site.port, site.token);
    if let Some(rest) = request.path.strip_prefix(AUTH_PREFIX) {
        let Some(entry) = rest
            .strip_prefix(site.token.as_str())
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
        let cookie = format!("Cookie: frame_token_{}={}\r\n", server.port, server.token);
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
    fn refuses_other_methods_and_stops_with_the_last_holder() {
        let root = std::env::temp_dir().join(format!("frame_web_stop_{}", std::process::id()));
        fs::create_dir_all(&root).expect("create root");
        let server = AssetServer::shared(&root).expect("server");
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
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
