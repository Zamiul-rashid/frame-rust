//! The mpv options of stream mode in the Linux player: silent logging so signed URLs never reach
//! stderr, a bounded network cache, the FFmpeg `protocol_whitelist` for sub-resources, HTTP
//! reconnection and TLS certificate verification against the system CA bundle. The Windows player
//! keeps its own inline list in `player.rs`.
//!
//! mpv hands `tls-verify` and `tls-ca-file` on to FFmpeg for HLS playlists, segments and
//! external audio tracks as well as for the file that is loaded.

use crate::error::{Result, VideoError};
use crate::mpv_ffi::MpvHandle;

/// Restricts the protocols the FFmpeg demuxer may open (for example HLS segments). mpv splits
/// key/value list options at commas, so the protocol list has to be bracketed.
///
/// This does not stop an HTTPS server from redirecting to plain HTTP.
const PROTOCOL_WHITELIST: &str = "protocol_whitelist=[https,tls,tcp,hls,crypto]";

/// Pre-init options of stream mode that may be skipped when libmpv rejects them.
const STREAM_OPTIONS: [(&str, &str); 7] = [
    ("terminal", "no"),
    ("msg-level", "all=no"),
    ("cache", "yes"),
    ("demuxer-max-bytes", "64MiB"),
    ("demuxer-max-back-bytes", "16MiB"),
    ("demuxer-readahead-secs", "25"),
    (
        "stream-lavf-o",
        "reconnect=1,reconnect_streamed=1,reconnect_delay_max=5",
    ),
];

/// Forces FFmpeg's demuxers. Without this, when the whitelist makes FFmpeg refuse a playlist,
/// mpv re-reads it with its own playlist demuxer and opens the refused entries itself.
const FORCED_DEMUXERS: [(&str, &str); 2] = [("demuxer", "lavf"), ("audio-demuxer", "lavf")];

/// Where distributions keep the system CA bundle (Debian, Fedora, then the OpenSSL default).
const CA_BUNDLES: [&str; 3] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];

/// Returns the first of `candidates` that is a non-empty file.
fn find_ca_bundle<'a>(candidates: &[&'a str]) -> Result<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|path| std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0))
        .ok_or(VideoError::NoCaBundle)
}

/// Applies stream mode to `handle`; call before `mpv_initialize`.
///
/// # Errors
///
/// Fails when the protocol whitelist, the forced demuxers or certificate verification cannot be
/// set (including when there is no CA bundle): playing a remote stream without them is not
/// acceptable. Other rejected options are only logged.
pub(crate) fn apply(handle: &MpvHandle, include_audio: bool) -> Result<()> {
    for (opt, val) in STREAM_OPTIONS {
        if let Err(err) = handle.set_option_string(opt, val) {
            tracing::debug!(option = opt, error = %err, "optional stream mpv option skipped");
        }
    }
    handle.set_option_string("demuxer-lavf-o", PROTOCOL_WHITELIST)?;
    for (opt, val) in FORCED_DEMUXERS {
        handle.set_option_string(opt, val)?;
    }
    handle.set_option_string("tls-ca-file", find_ca_bundle(&CA_BUNDLES)?)?;
    handle.set_option_string("tls-verify", "yes")?;
    // Only used to recognize certificate failures; the text may hold signed URLs and is dropped.
    handle.request_log_messages("error")?;
    if !include_audio {
        let _ = handle.set_option_string("aid", "no");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::mpv_ffi::{MPV_END_FILE_REASON_REDIRECT, MpvEventKind, MpvLibrary};

    fn handle(stream_mode: bool, control_whitelist: Option<&str>) -> Option<MpvHandle> {
        let Ok(lib) = MpvLibrary::load(None) else {
            eprintln!("SKIPPED: libmpv is not installed");
            return None;
        };
        let handle = lib.create_handle().unwrap();
        for (opt, val) in [
            ("config", "no"),
            ("ytdl", "no"),
            ("vo", "null"),
            ("ao", "null"),
        ] {
            handle.set_option_string(opt, val).unwrap();
        }
        if stream_mode {
            apply(&handle, false).unwrap();
        }
        if let Some(list) = control_whitelist {
            handle.set_option_string("demuxer-lavf-o", list).unwrap();
        }
        handle.initialize().unwrap();
        Some(handle)
    }

    /// Loads `path` and reports whether it played (`true`) or failed (`false`).
    fn plays(handle: &MpvHandle, path: &Path) -> bool {
        handle
            .command(&["loadfile", &path.to_string_lossy()])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            for event in handle.drain_events_detailed() {
                match event {
                    MpvEventKind::FileLoaded => return true,
                    // A redirect means mpv is about to open the playlist's entries itself.
                    MpvEventKind::EndFile { reason, .. }
                        if reason != MPV_END_FILE_REASON_REDIRECT =>
                    {
                        return false;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("frame-video-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn playlist(dir: &Path, segment: &str) -> PathBuf {
        let path = dir.join("list.m3u8");
        std::fs::write(
            &path,
            format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n{segment}\n\
                 #EXT-X-ENDLIST\n"
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn whitelist_is_accepted_and_read_back() {
        let Some(handle) = handle(true, None) else {
            return;
        };
        let whitelist = handle
            .get_property_string("demuxer-lavf-o")
            .unwrap_or_default();
        assert!(whitelist.starts_with("protocol_whitelist=https,tls,tcp,hls,crypto"));
        assert_eq!(
            handle.get_property_string("demuxer").as_deref(),
            Some("lavf")
        );
        assert_eq!(handle.get_property_string("aid").as_deref(), Some("no"));
    }

    #[test]
    fn http_sub_resource_is_refused_in_stream_mode() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let dir = scratch("http");
        let list = playlist(
            &dir,
            &format!("http://{}/seg.ts", listener.local_addr().unwrap()),
        );
        let connected = || {
            let mut any = false;
            while listener.accept().is_ok() {
                any = true;
            }
            any
        };

        let Some(strict) = handle(true, None) else {
            return;
        };
        assert!(!plays(&strict, &list));
        assert!(!connected(), "stream mode opened an http:// sub-resource");

        // Control: with http allowed the same playlist does reach the server.
        let control = handle(false, Some("protocol_whitelist=[file,http,tcp]")).unwrap();
        control
            .command(&["loadfile", &list.to_string_lossy()])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reached = false;
        while !reached && Instant::now() < deadline {
            reached = connected();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reached, "control never connected");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_sub_resource_is_refused_in_stream_mode() {
        let dir = scratch("file");
        let segment = dir.join("seg.ts");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .args([
                "testsrc=size=64x64:rate=10:duration=2",
                "-c:v",
                "mpeg2video",
            ])
            .arg(&segment)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("SKIPPED: ffmpeg is not available to make a segment");
            return;
        }
        let list = playlist(&dir, &format!("file://{}", segment.display()));
        let Some(control) = handle(false, None) else {
            return;
        };
        assert!(plays(&control, &list), "control could not play the segment");
        let strict = handle(true, None).unwrap();
        assert!(
            !plays(&strict, &list),
            "stream mode opened a file:// segment"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A static HTTPS server for a directory, run by `python3`.
    struct TlsServer {
        child: Child,
        port: u16,
    }

    impl TlsServer {
        fn url(&self, file: &str) -> String {
            format!("https://localhost:{}/{file}", self.port)
        }
    }

    impl Drop for TlsServer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    const SERVER: &str = "
import functools, http.server, ssl, sys
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args): pass
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Quiet, directory=sys.argv[3]))
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_port, flush=True)
server.serve_forever()
";

    fn run_in(dir: &Path, program: &str, args: &str) -> bool {
        Command::new(program)
            .args(args.split_whitespace())
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn serve(dir: &Path, name: &str) -> Option<TlsServer> {
        let mut child = Command::new("python3")
            .args(["-I", "-c", SERVER])
            .args([format!("{name}.pem"), format!("{name}.key")])
            .arg(".")
            .current_dir(dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?)
            .read_line(&mut line)
            .ok()?;
        let port = line.trim().parse().ok();
        let mut server = TlsServer { child, port: 0 };
        server.port = port?;
        Some(server)
    }

    /// A throwaway CA (`ca.pem`), a `localhost` certificate it signed (`good`), a self-signed one
    /// (`self`), a video segment and an audio file.
    fn tls_fixtures(dir: &Path) -> Option<(TlsServer, TlsServer)> {
        const NEW_KEY: &str = "req -newkey rsa:2048 -nodes";
        std::fs::write(
            dir.join("leaf.ext"),
            "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n",
        )
        .ok()?;
        let made = run_in(
            dir,
            "openssl",
            &format!(
                "{NEW_KEY} -x509 -keyout ca.key -out ca.pem -days 2 -subj /CN=test-ca \
                 -addext basicConstraints=critical,CA:TRUE"
            ),
        ) && run_in(
            dir,
            "openssl",
            &format!("{NEW_KEY} -keyout good.key -out good.csr -subj /CN=localhost"),
        ) && run_in(
            dir,
            "openssl",
            "x509 -req -in good.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out good.pem \
             -days 2 -extfile leaf.ext",
        ) && run_in(
            dir,
            "openssl",
            &format!(
                "{NEW_KEY} -x509 -keyout self.key -out self.pem -days 2 -subj /CN=localhost \
                 -addext subjectAltName=DNS:localhost"
            ),
        ) && run_in(
            dir,
            "ffmpeg",
            "-v error -y -f lavfi -i testsrc=size=64x64:rate=10:duration=2 -c:v mpeg2video seg.ts",
        ) && run_in(
            dir,
            "ffmpeg",
            "-v error -y -f lavfi -i sine=duration=2 -c:a aac audio.aac",
        );
        if !made {
            return None;
        }
        Some((serve(dir, "good")?, serve(dir, "self")?))
    }

    /// Stream mode as shipped, except that `ca` replaces the system bundle. Only tests can do
    /// this: they set the option on the handle themselves.
    fn stream_handle(ca: Option<&Path>) -> Option<MpvHandle> {
        let lib = MpvLibrary::load(None).ok()?;
        let handle = lib.create_handle().unwrap();
        for (opt, val) in [
            ("config", "no"),
            ("ytdl", "no"),
            ("vo", "null"),
            ("ao", "null"),
        ] {
            handle.set_option_string(opt, val).unwrap();
        }
        apply(&handle, true).unwrap();
        if let Some(ca) = ca {
            handle
                .set_option_string("tls-ca-file", &ca.to_string_lossy())
                .unwrap();
        }
        handle.initialize().unwrap();
        Some(handle)
    }

    #[test]
    fn a_missing_ca_bundle_is_an_error() {
        let error = find_ca_bundle(&["/nonexistent/ca.crt", "/dev/null"]).unwrap_err();
        assert!(error.to_string().contains("no CA certificate bundle"));
    }

    #[test]
    fn stream_mode_verifies_certificates() {
        let dir = scratch("tls");
        let Some((good, selfsigned)) = tls_fixtures(&dir) else {
            eprintln!("SKIPPED: openssl, ffmpeg or python3 is not available");
            return;
        };
        if stream_handle(None).is_none() {
            eprintln!("SKIPPED: libmpv is not installed");
            return;
        }
        let ca = dir.join("ca.pem");
        let list = |name: &str, segment: String| {
            let text = format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n{segment}\n\
                 #EXT-X-ENDLIST\n"
            );
            std::fs::write(dir.join(name), text).unwrap();
        };
        list("good.m3u8", good.url("seg.ts"));
        list("bad.m3u8", selfsigned.url("seg.ts"));
        let loads =
            |ca: Option<&Path>, url: String| plays(&stream_handle(ca).unwrap(), Path::new(&url));

        // The system bundle does not know either certificate.
        assert!(!loads(None, selfsigned.url("seg.ts")), "self-signed file");
        assert!(!loads(None, selfsigned.url("good.m3u8")), "self-signed HLS");
        assert!(!loads(None, good.url("seg.ts")), "private CA not supplied");
        assert!(loads(Some(&ca), good.url("seg.ts")), "trusted file");
        assert!(loads(Some(&ca), good.url("good.m3u8")), "trusted HLS");
        assert!(
            !loads(Some(&ca), selfsigned.url("seg.ts")),
            "self-signed file"
        );
        assert!(
            !loads(Some(&ca), good.url("bad.m3u8")),
            "HLS segment from a self-signed server"
        );

        let player = stream_handle(Some(&ca)).unwrap();
        assert!(plays(&player, Path::new(&good.url("seg.ts"))));
        let add = |url: String| player.command(&["audio-add", &url, "select"]);
        assert!(
            add(selfsigned.url("audio.aac")).is_err(),
            "self-signed audio"
        );
        add(good.url("audio.aac")).expect("trusted audio");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Needs the network: `FRAME_TLS_CHECK_URL` names a public HTTPS media file or playlist.
    #[test]
    #[ignore = "opens a public URL"]
    fn public_https_plays_with_the_system_bundle() {
        let url = std::env::var("FRAME_TLS_CHECK_URL").expect("FRAME_TLS_CHECK_URL");
        let handle = stream_handle(None).expect("libmpv");
        handle
            .set_property_string("user-agent", "test-client/1.0")
            .unwrap();
        assert!(plays(&handle, Path::new(&url)), "{url}");
    }
}
