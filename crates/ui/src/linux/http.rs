//! HTTPS GET over `ureq` 3 + rustls, verified against the system certificate store
//! (`rustls-platform-verifier`). Replaces the WinHTTP helpers on Linux: HTTPS only, every
//! redirect hop is re-validated by the caller's host policy, bodies are size-capped and
//! streamed. Proxies come from the `ALL_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY` / `NO_PROXY`
//! variables (HTTP CONNECT and SOCKS). `socks5h` and `socks4a` leave name resolution to the
//! proxy; plain `socks5` and `socks4` resolve locally, so DNS queries bypass the proxy.
//! A proxy value that cannot be used fails the request instead of connecting directly.

use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig};

/// Maximum redirect hops followed before giving up.
const MAX_REDIRECTS: usize = 5;
/// Longest wait for a single read, like the WinHTTP receive timeout. A slow but moving
/// download is never cut off.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The variables `ureq` reads a proxy from, in its order of precedence.
const PROXY_VARIABLES: [&str; 6] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// `ureq` silently skips a proxy value it cannot use and may then connect directly; refuse
/// instead. The value is not echoed, as it may hold a password.
fn check_proxy_env(var: impl Fn(&str) -> Option<OsString>) -> Result<(), String> {
    for name in PROXY_VARIABLES {
        let Some(value) = var(name).filter(|v| !v.is_empty()) else {
            continue;
        };
        return match value.to_str() {
            Some(url) if ureq::Proxy::new(url).is_ok() && port_is_valid(url) => Ok(()),
            _ => Err(format!(
                "`{name}` is not a usable proxy URL (http, https, socks4, socks4a, socks5 or \
                 socks5h); refusing to connect without it"
            )),
        };
    }
    Ok(())
}

/// `ureq` replaces a port it cannot parse with the scheme's default one.
fn port_is_valid(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let after_address = host_port
        .rsplit_once(']')
        .map_or(host_port, |(_, port)| port);
    after_address
        .split_once(':')
        .is_none_or(|(_, port)| port.parse::<u16>().is_ok())
}

/// Validates an absolute redirect target and splits it into `(host, path)`.
pub(crate) type RedirectCheck = fn(&str) -> Result<(String, String), String>;

/// Per-request policy.
pub(crate) struct Options<'a> {
    /// `User-Agent` header value.
    pub user_agent: &'a str,
    /// `Accept` header value, if any.
    pub accept: Option<&'a str>,
    /// Whether `accept` is repeated on redirected requests.
    pub accept_on_redirect: bool,
    /// Body size cap in bytes.
    pub max_bytes: usize,
    /// Stop quietly at the cap instead of failing.
    pub truncate: bool,
    /// `None` refuses redirects; otherwise every hop must pass this check.
    pub redirects: Option<RedirectCheck>,
}

/// Why a request failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HttpError {
    /// DNS, TCP, TLS or timeout failure before a response arrived.
    Transport(String),
    /// Non-success status code.
    Status(u16),
    /// Redirect refused by policy.
    Redirect(String),
    /// Body larger than the cap.
    TooLarge,
    /// Connection failed while reading the body.
    Body(String),
    /// The caller's chunk sink failed.
    Sink(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) | Self::Redirect(e) | Self::Sink(e) => f.write_str(e),
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::TooLarge => f.write_str("response exceeded the safety limit"),
            Self::Body(e) => write!(f, "failed reading response: {e}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// Response head plus a streaming body.
pub(crate) struct Reply {
    /// Status code.
    pub status: u16,
    /// `Location` header.
    pub location: Option<String>,
    /// `Content-Length` header.
    pub content_length: Option<u64>,
    /// Response body.
    pub body: Box<dyn Read>,
}

/// One request/response exchange without redirect handling. Replaced by a double in tests.
pub(crate) trait Transport {
    /// Sends `GET url`.
    fn send(&self, url: &str, user_agent: &str, accept: Option<&str>) -> Result<Reply, String>;
}

struct UreqTransport(ureq::Agent);

impl UreqTransport {
    /// `https_only` is relaxed only by the loopback tests.
    fn new(https_only: bool, stall: Duration) -> Self {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let config = ureq::Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_resolve(Some(Duration::from_secs(10)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_send_request(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(stall))
            .timeout_per_read(Some(stall))
            .tls_config(tls)
            .build();
        Self(config.into())
    }
}

impl Transport for UreqTransport {
    fn send(&self, url: &str, user_agent: &str, accept: Option<&str>) -> Result<Reply, String> {
        let mut request = self.0.get(url).header("User-Agent", user_agent);
        if let Some(value) = accept {
            request = request.header("Accept", value);
        }
        let response = request.call().map_err(|e| e.to_string())?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        Ok(Reply {
            status: response.status().as_u16(),
            location: header("location"),
            content_length: header("content-length").and_then(|v| v.parse().ok()),
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

/// Performs `GET https://{host}{path}`, handing body chunks to `on_chunk` together with the
/// server-reported total length (`0` if unknown).
pub(crate) fn get<F>(
    host: &str,
    path: &str,
    options: &Options<'_>,
    on_chunk: F,
) -> Result<(), HttpError>
where
    F: FnMut(&[u8], u64) -> Result<(), String>,
{
    check_proxy_env(|name| std::env::var_os(name)).map_err(HttpError::Transport)?;
    get_with(
        &UreqTransport::new(true, STALL_TIMEOUT),
        host,
        path,
        options,
        on_chunk,
    )
}

/// Turns a `Location` value into an absolute `https://` URL relative to `host`.
fn absolute_location(host: &str, location: &str) -> Result<String, HttpError> {
    if location.starts_with("https://") {
        Ok(location.to_string())
    } else if location.starts_with("//") {
        Ok(format!("https:{location}"))
    } else if location.starts_with('/') {
        Ok(format!("https://{host}{location}"))
    } else {
        Err(HttpError::Redirect(format!(
            "refusing non-HTTPS redirect to `{location}`"
        )))
    }
}

/// [`get`] over an injected [`Transport`].
pub(crate) fn get_with<F>(
    transport: &dyn Transport,
    host: &str,
    path: &str,
    options: &Options<'_>,
    mut on_chunk: F,
) -> Result<(), HttpError>
where
    F: FnMut(&[u8], u64) -> Result<(), String>,
{
    let mut host = host.to_string();
    let mut path = path.to_string();
    for hop in 0..=MAX_REDIRECTS {
        let url = format!("https://{host}{path}");
        let accept = options
            .accept
            .filter(|_| hop == 0 || options.accept_on_redirect);
        let mut reply = transport
            .send(&url, options.user_agent, accept)
            .map_err(HttpError::Transport)?;
        if let Some(check) = options.redirects
            && matches!(reply.status, 301 | 302 | 303 | 307 | 308)
        {
            if hop == MAX_REDIRECTS {
                break;
            }
            let location = reply.location.ok_or_else(|| {
                HttpError::Redirect("redirect response missing Location header".to_string())
            })?;
            let next = absolute_location(&host, &location)?;
            (host, path) = check(&next).map_err(HttpError::Redirect)?;
            continue;
        }
        if !(200..300).contains(&reply.status) {
            return Err(HttpError::Status(reply.status));
        }

        let total = reply.content_length.unwrap_or(0);
        let mut read_total = 0usize;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let got = match reply.body.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(HttpError::Body(e.to_string())),
            };
            let room = options.max_bytes - read_total;
            if got > room {
                if !options.truncate {
                    return Err(HttpError::TooLarge);
                }
                return on_chunk(&buf[..room], total).map_err(HttpError::Sink);
            }
            read_total += got;
            on_chunk(&buf[..got], total).map_err(HttpError::Sink)?;
        }
    }
    Err(HttpError::Redirect("too many HTTPS redirects".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;

    /// `(status, location, body)` of one scripted response.
    type Scripted = (u16, Option<&'static str>, &'static [u8]);

    /// Scripted transport, recording what was sent.
    #[derive(Default)]
    struct Fake {
        replies: RefCell<Vec<Scripted>>,
        sent: RefCell<Vec<(String, Option<String>)>>,
    }

    impl Fake {
        fn new(replies: &[Scripted]) -> Self {
            Self {
                replies: RefCell::new(replies.to_vec()),
                sent: RefCell::default(),
            }
        }
    }

    impl Transport for Fake {
        fn send(&self, url: &str, _ua: &str, accept: Option<&str>) -> Result<Reply, String> {
            self.sent
                .borrow_mut()
                .push((url.to_string(), accept.map(str::to_string)));
            let mut replies = self.replies.borrow_mut();
            if replies.is_empty() {
                return Err("offline".to_string());
            }
            let (status, location, body) = replies.remove(0);
            Ok(Reply {
                status,
                location: location.map(str::to_string),
                content_length: Some(body.len() as u64),
                body: Box::new(Cursor::new(body)),
            })
        }
    }

    fn only_ok_hosts(url: &str) -> Result<(String, String), String> {
        let rest = url.strip_prefix("https://").ok_or("not https")?;
        let (host, path) = rest.split_once('/').ok_or("no path")?;
        if host.ends_with(".ok") {
            Ok((host.to_string(), format!("/{path}")))
        } else {
            Err(format!("untrusted {host}"))
        }
    }

    fn options(max_bytes: usize, redirects: Option<RedirectCheck>) -> Options<'static> {
        Options {
            user_agent: "test",
            accept: Some("a/b"),
            accept_on_redirect: false,
            max_bytes,
            truncate: false,
            redirects,
        }
    }

    fn run(fake: &Fake, opts: &Options<'_>) -> Result<Vec<u8>, HttpError> {
        let mut out = Vec::new();
        get_with(fake, "a.ok", "/x", opts, |c, _| {
            out.extend_from_slice(c);
            Ok(())
        })
        .map(|()| out)
    }

    /// Serves one plain-HTTP loopback response, sending `chunks` bytes `gap` apart.
    fn drip_server(chunks: usize, gap: Duration) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 4096]);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {chunks}\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            for _ in 0..chunks {
                std::thread::sleep(gap);
                if stream.write_all(b"x").is_err() {
                    return;
                }
            }
        });
        url
    }

    fn drip(chunks: usize, gap_ms: u64, stall_ms: u64) -> std::io::Result<usize> {
        let url = drip_server(chunks, Duration::from_millis(gap_ms));
        let transport = UreqTransport::new(false, Duration::from_millis(stall_ms));
        let mut reply = transport.send(&url, "test", None).unwrap();
        let mut body = Vec::new();
        reply.body.read_to_end(&mut body)?;
        Ok(body.len())
    }

    #[test]
    fn slow_downloads_finish_but_stalled_ones_time_out() {
        // 2.4 s in total, well past the 800 ms stall limit, but never idle that long.
        assert_eq!(drip(12, 200, 800).unwrap(), 12);
        assert!(drip(2, 2000, 500).is_err());
    }

    #[test]
    fn follows_validated_redirects_and_drops_accept() {
        let fake = Fake::new(&[
            (302, Some("/y"), b""),
            (307, Some("//b.ok/z"), b""),
            (200, None, b"hello"),
        ]);
        let out = run(&fake, &options(100, Some(only_ok_hosts))).unwrap();
        assert_eq!(out, b"hello");
        let sent = fake.sent.borrow();
        assert_eq!(sent[0], ("https://a.ok/x".into(), Some("a/b".into())));
        assert_eq!(sent[1], ("https://a.ok/y".into(), None));
        assert_eq!(sent[2], ("https://b.ok/z".into(), None));
    }

    #[test]
    fn refuses_untrusted_downgraded_missing_and_disabled_redirects() {
        for location in [
            "https://evil.com/p",
            "//evil.com/p",
            "http://a.ok/p",
            "p/relative",
        ] {
            let fake = Fake::new(&[(302, Some(location), b""), (200, None, b"never")]);
            let err = run(&fake, &options(100, Some(only_ok_hosts))).unwrap_err();
            assert!(matches!(err, HttpError::Redirect(_)), "{location}: {err}");
            assert_eq!(fake.sent.borrow().len(), 1, "{location}");
        }
        let fake = Fake::new(&[(302, None, b"")]);
        assert!(run(&fake, &options(100, Some(only_ok_hosts))).is_err());
        let fake = Fake::new(&[(302, Some("/y"), b"")]);
        assert_eq!(run(&fake, &options(100, None)), Err(HttpError::Status(302)));
        const LOOP: (u16, Option<&str>, &[u8]) = (302, Some("/y"), b"");
        let fake = Fake::new(&[LOOP; 6]);
        assert!(matches!(
            run(&fake, &options(100, Some(only_ok_hosts))),
            Err(HttpError::Redirect(_))
        ));
        assert_eq!(fake.sent.borrow().len(), 6);
    }

    #[test]
    fn enforces_status_size_cap_and_sink_errors() {
        let fake = Fake::new(&[(429, None, b"")]);
        assert_eq!(run(&fake, &options(100, None)), Err(HttpError::Status(429)));
        let fake = Fake::new(&[(200, None, b"hello")]);
        assert_eq!(run(&fake, &options(4, None)), Err(HttpError::TooLarge));
        let fake = Fake::new(&[(200, None, b"hello")]);
        assert_eq!(run(&fake, &options(5, None)).unwrap(), b"hello");
        let fake = Fake::new(&[(200, None, b"hello")]);
        let mut truncating = options(4, None);
        truncating.truncate = true;
        assert_eq!(run(&fake, &truncating).unwrap(), b"hell");
        let fake = Fake::new(&[(200, None, b"hello")]);
        let err = get_with(&fake, "a.ok", "/", &options(100, None), |_, _| {
            Err("disk full".to_string())
        })
        .unwrap_err();
        assert_eq!(err, HttpError::Sink("disk full".to_string()));
        assert!(matches!(
            run(&Fake::default(), &options(1, None)),
            Err(HttpError::Transport(_))
        ));
    }

    /// Runs one real [`get`] when [`probe`] re-runs this binary with proxy variables set.
    #[test]
    fn proxy_probe_child() {
        let Ok(host) = std::env::var("FRAME_UI_PROXY_PROBE") else {
            return;
        };
        let err = get(&host, "/", &options(16, None), |_, _| Ok(())).unwrap_err();
        println!("probe error: {err}");
    }

    /// Requests `https://{host}/` in a child process whose only proxy setting is `proxy`.
    fn probe(proxy: &str, host: &str) -> String {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "linux::http::tests::proxy_probe_child",
            "--nocapture",
        ]);
        for name in PROXY_VARIABLES.iter().chain(&["NO_PROXY", "no_proxy"]) {
            child.env_remove(name);
        }
        let out = child
            .env("ALL_PROXY", proxy)
            .env("FRAME_UI_PROXY_PROBE", host)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("probe error: "), "{text}");
        text
    }

    /// Loopback SOCKS4/5 stub: reports the requested target and refuses the connection.
    fn socks_stub() -> (u16, std::sync::mpsc::Receiver<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut read = |n: usize| {
                let mut buf = vec![0u8; n];
                (&s).read_exact(&mut buf).unwrap();
                buf
            };
            let cstring = |read: &mut dyn FnMut(usize) -> Vec<u8>| {
                let mut out = Vec::new();
                loop {
                    match read(1)[0] {
                        0 => return String::from_utf8(out).unwrap(),
                        b => out.push(b),
                    }
                }
            };
            let version = read(1)[0];
            let (target, refusal): (String, &[u8]) = if version == 5 {
                let methods = read(1)[0];
                read(methods.into());
                (&s).write_all(&[5, 0]).unwrap();
                let atyp = read(4)[3];
                let target = match atyp {
                    3 => {
                        let len = read(1)[0];
                        format!("name {}", String::from_utf8(read(len.into())).unwrap())
                    }
                    1 => {
                        read(4);
                        "address".to_string()
                    }
                    _ => {
                        read(16);
                        "address".to_string()
                    }
                };
                read(2);
                (target, &[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
            } else {
                let head = read(7);
                cstring(&mut read);
                let target = if head[3..6] == [0, 0, 0] {
                    format!("name {}", cstring(&mut read))
                } else {
                    "address".to_string()
                };
                (target, &[0, 91, 0, 0, 0, 0, 0, 0])
            };
            let _ = s.write_all(refusal);
            let _ = tx.send(format!("socks{version} {target}"));
        });
        (port, rx)
    }

    #[test]
    fn socks_proxies_receive_the_request() {
        let wait = Duration::from_secs(20);
        // `.invalid` never resolves locally, so the name can only be resolved by the proxy.
        for (scheme, host, expected) in [
            (
                "socks5h",
                "frame-proxy-test.invalid",
                "socks5 name frame-proxy-test.invalid",
            ),
            (
                "socks4a",
                "frame-proxy-test.invalid",
                "socks4 name frame-proxy-test.invalid",
            ),
            ("socks5", "localhost", "socks5 address"),
        ] {
            let (port, seen) = socks_stub();
            probe(&format!("{scheme}://127.0.0.1:{port}"), host);
            assert_eq!(seen.recv_timeout(wait).unwrap(), expected, "{scheme}");
        }
    }

    #[test]
    fn unusable_proxy_values_never_fall_back_to_a_direct_connection() {
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let host = target.local_addr().unwrap().to_string();
        for proxy in ["socks6://127.0.0.1:1", "http://", "socks5://127.0.0.1:x"] {
            let out = probe(proxy, &host);
            assert!(out.contains("not a usable proxy URL"), "{proxy}: {out}");
            let err = target.accept().unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock, "{proxy}");
        }
        // The first non-empty variable decides; unset and empty ones are skipped.
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert!(check_proxy_env(env(&[])).is_ok());
        assert!(check_proxy_env(env(&[("ALL_PROXY", ""), ("http_proxy", "h:1")])).is_ok());
        assert!(check_proxy_env(env(&[("HTTPS_PROXY", "ftp://h")])).is_err());
        assert!(check_proxy_env(env(&[("ALL_PROXY", "socks5://u:p@[::1]:1080/")])).is_ok());
        assert!(check_proxy_env(env(&[("ALL_PROXY", "http://h:70000")])).is_err());
    }
}
