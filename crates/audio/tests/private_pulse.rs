//! End-to-end check of Linux loopback capture and other-app detection against a throw-away
//! PipeWire server (`pipewire`, `wireplumber -p policy`, `pipewire-pulse` and one null sink) in a
//! temporary `XDG_RUNTIME_DIR`. The desktop's own sound server and hardware are never touched.
//!
//! Own streams are produced the way the wallpapers produce them: scene sound (rodio through
//! `pipewire-alsa`) in this process and in a second worker, `mpv` with its default (native
//! PipeWire) output as libmpv does, and a stand-in carrying the web host's application id.
//!
//! Needs `pipewire`, `wireplumber`, `pipewire-pulse`, `pipewire-alsa`, `pw-cli`, `pw-metadata`,
//! `dbus-daemon`, `mpv`, `aplay`, `bwrap` and `setsid`. Run with:
//! `cargo test -p frame-audio --test private_pulse -- --ignored --nocapture`

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use frame_audio::{
    AudioSpectrumSnapshot, OtherAudioMonitor, SceneSoundPlayer, SoundLayerSpec, SoundPlaybackMode,
    WasapiLoopbackCapture,
};

/// Set in the copy of this test that plays scene sound as a second `frame-tools` worker.
const WORKER: &str = "FRAME_AUDIO_PRIVATE_WORKER";
const INSIDE: &str = "FRAME_AUDIO_PRIVATE_SERVER";
const PULSE_PID: &str = "FRAME_AUDIO_PRIVATE_PULSE_PID";
const TEST: &str = "capture_and_detection_against_a_private_server";

/// Kills the servers this test started, newest first.
struct Servers(Vec<Child>);

impl Drop for Servers {
    fn drop(&mut self) {
        for child in self.0.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn isolate(command: &mut Command, dir: &Path) {
    let runtime = dir.join("rt");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("PIPEWIRE_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env(
            "PULSE_SERVER",
            format!("unix:{}", runtime.join("pulse/native").display()),
        )
        .env("PIPEWIRE_REMOTE", runtime.join("pipewire-0"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", runtime.join("bus").display()),
        );
}

fn server(dir: &Path, program: &str, args: &[&str]) -> Child {
    let mut command = Command::new(program);
    command.args(args);
    isolate(&mut command, dir);
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start {program}: {e}"))
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{program} {args:?} failed");
}

fn null_sink(name: &str, priority: u32) {
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            &format!(
                "{{ factory.name=support.null-audio-sink node.name={name} media.class=Audio/Sink \
                 object.linger=true audio.position=[FL FR] priority.session={priority} }}"
            ),
        ],
    );
}

fn mpv_args(source: &str, seconds: u32) -> Vec<String> {
    [
        "--no-config",
        "--really-quiet",
        "--ao=pulse",
        "--no-video",
        &format!("--length={seconds}"),
        source,
    ]
    .map(str::to_string)
    .to_vec()
}

/// Plays from a process that is not a descendant of this test, i.e. "another application".
fn play_elsewhere(source: &str, seconds: u32) {
    play_elsewhere_on(source, seconds, None);
}

fn play_elsewhere_on(source: &str, seconds: u32, device: Option<&str>) {
    let status = Command::new("setsid")
        .arg("-f")
        .arg("mpv")
        .args(device.map(|d| format!("--audio-device={d}")))
        .args(mpv_args(source, seconds))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait_for(seconds: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        sleep(Duration::from_millis(20));
    }
    false
}

fn loudest(bands: &[f32]) -> (usize, f32) {
    bands
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap()
}

fn describe(label: &str, snap: &AudioSpectrumSnapshot, other: bool) {
    let (band, value) = loudest(&snap.left_64);
    println!(
        "{label}: peak={:.3} loudest_left_band={band} ({value:.3}) other_app_playing={other}",
        snap.peak
    );
}

const TONE: &str = "av://lavfi:sine=frequency=1000:sample_rate=48000";
/// Band of 1 kHz in the 64 logarithmic bands from 25 Hz to 16 kHz.
const TONE_BANDS: std::ops::RangeInclusive<usize> = 34..=39;

/// The state PipeWire reports for a node, e.g. `"suspended"` or `"running"`.
fn node_state(name: &str) -> String {
    let out = Command::new("pw-cli")
        .args(["info", name])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            line.split_once("state: ")
                .map(|(_, state)| state.to_string())
        })
        .unwrap_or_default()
}

/// A looping 1 kHz scene sound layer, as a scene wallpaper plays it.
fn scene_sound() -> SceneSoundPlayer {
    let samples = 48_000u32;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + samples * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes()); // PCM
    wav.extend(1u16.to_le_bytes()); // mono
    wav.extend(samples.to_le_bytes());
    wav.extend((samples * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((samples * 2).to_le_bytes());
    for i in 0..samples {
        let phase = i as f32 * 1000.0 * std::f32::consts::TAU / samples as f32;
        wav.extend(((phase.sin() * 16_000.0) as i16).to_le_bytes());
    }
    SceneSoundPlayer::start(
        vec![SoundLayerSpec {
            name: "tone".into(),
            tracks: vec![wav],
            volume: 1.0,
            mode: SoundPlaybackMode::Loop,
            start_silent: false,
        }],
        1.0,
        false,
    )
}

/// Runs `command` detached, so that it is not a descendant of this test.
fn detached(command: &[&str], envs: &[(&str, &str)]) {
    let status = Command::new("setsid")
        .arg("-f")
        .args(command)
        .envs(envs.iter().copied())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

/// The sound must be heard, and must never count as another application's.
fn assert_own(label: &str, capture: &WasapiLoopbackCapture, other: &OtherAudioMonitor) {
    assert!(
        wait_for(4, || capture.snapshot().peak > 0.1),
        "{label} is inaudible"
    );
    let until = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < until {
        assert!(
            !other.is_other_app_playing(),
            "{label} counted as another app"
        );
        sleep(Duration::from_millis(20));
    }
    println!("own stream ({label}): heard, not counted");
}

/// Another application's sound must be detected and released again.
fn assert_other(label: &str, command: &[&str], other: &OtherAudioMonitor) {
    detached(command, &[]);
    assert!(
        wait_for(4, || other.is_other_app_playing()),
        "{label} not detected"
    );
    assert!(
        wait_for(8, || !other.is_other_app_playing()),
        "{label} never released"
    );
    println!("other app ({label}): detected, then released");
}

/// Every producer of wallpaper sound, then other programs that name no usable process id on
/// their stream either.
fn own_and_foreign_streams(capture: &WasapiLoopbackCapture, other: &OtherAudioMonitor) {
    let dir = std::env::temp_dir().join(format!("frame-audio-own-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Programs run under frame-rust's executable name, as a second worker would.
    let link = |name: &str, target: &Path| {
        let path = dir.join(name);
        std::os::unix::fs::symlink(target, &path).unwrap();
        path.display().to_string()
    };
    let worker = link("frame-tools", &std::env::current_exe().unwrap());
    let worker_mpv = link("frame-tools-mpv", Path::new("/usr/bin/mpv"));
    let settle = || {
        assert!(wait_for(8, || capture.snapshot().is_silent()));
        sleep(Duration::from_millis(1000));
    };
    let mpv = |program: &str, seconds: u32| {
        [
            program,
            "--no-config",
            "--really-quiet",
            "--no-video",
            &format!("--length={seconds}"),
            TONE,
        ]
        .map(str::to_string)
    };

    let sound = scene_sound();
    assert_own("scene sound", capture, other);
    // A real other app is still noticed while our own sound plays.
    let foreign = mpv("mpv", 3);
    let foreign: Vec<&str> = foreign.iter().map(String::as_str).collect();
    assert_other("native PipeWire player", &foreign, other);
    drop(sound);
    settle();

    detached(&[&worker, "--exact", TEST, "--ignored"], &[(WORKER, "1")]);
    assert_own("scene sound of a second worker", capture, other);
    settle();

    let args = mpv("mpv", 4);
    let mut child = Command::new(&args[0]).args(&args[1..]).spawn().unwrap();
    assert_own("video, default output, child process", capture, other);
    child.wait().unwrap();
    settle();

    let args = mpv(&worker_mpv, 4);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    detached(&args, &[]);
    assert_own("video, default output, second worker", capture, other);
    settle();

    let web = mpv("mpv", 4);
    let mut web: Vec<&str> = web.iter().map(String::as_str).collect();
    web.insert(1, "--ao=pulse");
    web.insert(1, "--audio-client-name=io.github.frame_rust.Wallpaper");
    detached(&web, &[]);
    assert_own("web host application id", capture, other);
    settle();

    let wav = dir.join("other.wav").display().to_string();
    let tone = "sine=frequency=1000:sample_rate=48000:duration=3";
    run("ffmpeg", &["-v", "error", "-f", "lavfi", "-i", tone, &wav]);
    assert_other("ALSA program", &["aplay", "-q", &wav], other);
    settle();
    let sandbox = [
        "bwrap",
        "--unshare-pid",
        "--die-with-parent",
        "--dev-bind",
        "/",
        "/",
        "--proc",
        "/proc",
    ];
    let mut boxed: Vec<&str> = sandbox.to_vec();
    boxed.extend(["mpv", "--no-config", "--really-quiet", "--ao=pulse", &wav]);
    assert_other("sandboxed PulseAudio player", &boxed, other);
    settle();
    let _ = std::fs::remove_dir_all(&dir);
}

fn checks() {
    // Pausing and stopping while the capture is still connecting.
    let mut early = WasapiLoopbackCapture::start();
    early.set_paused(true);
    assert!(early.snapshot().is_silent());
    early.set_paused(false);
    let begin = Instant::now();
    early.stop();
    assert!(begin.elapsed() < Duration::from_secs(1));

    let mut capture = WasapiLoopbackCapture::start();
    let mut other = OtherAudioMonitor::start();
    sleep(Duration::from_millis(1500));
    describe("idle", &capture.snapshot(), other.is_other_app_playing());
    assert!(capture.snapshot().is_silent());
    assert!(!other.is_other_app_playing());
    // Listening alone lets an idle output suspend; the tone below is still captured.
    assert!(
        wait_for(15, || node_state("frame_null").contains("suspended")),
        "the idle output stays {}",
        node_state("frame_null")
    );
    println!(
        "idle output with capture open: {}",
        node_state("frame_null")
    );

    // Our own child process is heard by the capture but is not "another app".
    let mut own = Command::new("mpv").args(mpv_args(TONE, 4)).spawn().unwrap();
    assert!(wait_for(4, || capture.snapshot().peak > 0.2));
    sleep(Duration::from_millis(1800));
    describe(
        "own tone",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );
    assert!(TONE_BANDS.contains(&loudest(&capture.snapshot().left_64).0));
    assert!(TONE_BANDS.contains(&loudest(&capture.snapshot().right_64).0));
    assert!(!other.is_other_app_playing(), "own process counted");
    own.wait().unwrap();
    assert!(wait_for(3, || capture.snapshot().is_silent()));

    own_and_foreign_streams(&capture, &other);

    play_elsewhere(TONE, 6);
    let begin = Instant::now();
    assert!(wait_for(5, || other.is_other_app_playing()));
    println!("other app detected after {:?}", begin.elapsed());
    sleep(Duration::from_millis(1600));
    describe(
        "other tone",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );
    assert!(other.is_other_app_playing());
    assert!(TONE_BANDS.contains(&loudest(&capture.snapshot().left_64).0));

    capture.set_paused(true);
    sleep(Duration::from_millis(300));
    assert!(capture.snapshot().is_silent());
    capture.set_paused(false);
    assert!(wait_for(3, || capture.snapshot().peak > 0.2), "no resume");
    println!("pause releases, resume restores: ok");

    assert!(wait_for(6, || !other.is_other_app_playing()));
    assert!(wait_for(3, || capture.snapshot().is_silent()));
    describe(
        "tone ended",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );

    // An open but silent stream does not count.
    play_elsewhere("av://lavfi:anullsrc=sample_rate=48000", 4);
    sleep(Duration::from_millis(2500));
    describe(
        "silent stream",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );
    assert!(!other.is_other_app_playing(), "silent stream counted");
    sleep(Duration::from_millis(2000));

    // Capture follows the default output: a tone on a second sink is not heard until that sink
    // becomes the default.
    null_sink("frame_second", 100);
    sleep(Duration::from_millis(500));
    play_elsewhere_on(TONE, 9, Some("pulse/frame_second"));
    assert!(wait_for(5, || other.is_other_app_playing()));
    sleep(Duration::from_millis(500));
    assert!(capture.snapshot().is_silent(), "heard a non-default sink");
    run(
        "pw-metadata",
        &[
            "0",
            "default.configured.audio.sink",
            "{ \"name\": \"frame_second\" }",
            "Spa:String:JSON",
        ],
    );
    assert!(
        wait_for(5, || capture.snapshot().peak > 0.2),
        "not followed"
    );
    describe(
        "after default sink change",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );
    sleep(Duration::from_millis(8000));

    // A server that hangs long enough for requests to time out is picked up again.
    let pid = std::env::var(PULSE_PID).unwrap();
    run("kill", &["-STOP", &pid]);
    sleep(Duration::from_millis(5000));
    let while_hung = other.is_other_app_playing();
    run("kill", &["-CONT", &pid]);
    assert!(!while_hung);
    play_elsewhere(TONE, 14);
    assert!(
        wait_for(14, || other.is_other_app_playing()),
        "detection stayed off after a timeout"
    );
    println!("hung server: detection came back");
    assert!(wait_for(16, || !other.is_other_app_playing()));

    // The server restarts underneath us.
    run("kill", &[&pid]);
    sleep(Duration::from_millis(1500));
    assert!(capture.snapshot().is_silent());
    assert!(!other.is_other_app_playing());
    let mut restarted = Command::new("pipewire-pulse")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    sleep(Duration::from_millis(1000));
    play_elsewhere(TONE, 12);
    let heard = wait_for(12, || {
        capture.snapshot().peak > 0.2 && other.is_other_app_playing()
    });
    describe(
        "after server restart",
        &capture.snapshot(),
        other.is_other_app_playing(),
    );

    let begin = Instant::now();
    capture.stop();
    other.stop();
    println!("stop took {:?}", begin.elapsed());
    let _ = restarted.kill();
    let _ = restarted.wait();
    assert!(heard, "did not reconnect");
    assert!(begin.elapsed() < Duration::from_secs(1));
}

#[test]
#[ignore = "needs the PipeWire daemons and mpv"]
fn capture_and_detection_against_a_private_server() {
    if std::env::var_os(WORKER).is_some() {
        let _sound = scene_sound();
        sleep(Duration::from_secs(4));
        return;
    }
    if std::env::var_os(INSIDE).is_some() {
        checks();
        return;
    }
    let dir = std::env::temp_dir().join(format!("frame-audio-pulse-{}", std::process::id()));
    for sub in ["rt", "config", "state"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    // A bus without service activation, so nothing else gets started on it.
    let bus_config = dir.join("bus.conf");
    std::fs::write(
        &bus_config,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen>\
             <auth>EXTERNAL</auth><policy context=\"default\"><allow send_destination=\"*\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            dir.join("rt/bus").display()
        ),
    )
    .unwrap();

    let status = {
        let mut servers = Servers(Vec::new());
        let config = format!("--config-file={}", bus_config.display());
        servers.0.push(server(
            &dir,
            "dbus-daemon",
            &[&config, "--nofork", "--nopidfile"],
        ));
        sleep(Duration::from_millis(300));
        servers.0.push(server(&dir, "pipewire", &[]));
        sleep(Duration::from_millis(700));
        // The `policy` profile loads no device monitors, so no hardware is opened.
        servers
            .0
            .push(server(&dir, "wireplumber", &["-p", "policy"]));
        sleep(Duration::from_millis(500));
        servers.0.push(server(&dir, "pipewire-pulse", &[]));
        let pulse_pid = servers.0.last().unwrap().id().to_string();
        sleep(Duration::from_millis(1000));

        let mut setup = Command::new("pw-cli");
        isolate(&mut setup, &dir);
        let created = setup
            .args([
                "create-node",
                "adapter",
                "{ factory.name=support.null-audio-sink node.name=frame_null \
                 media.class=Audio/Sink object.linger=true audio.position=[FL FR] \
                 priority.session=2000 }",
            ])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(created.success());
        sleep(Duration::from_millis(500));

        let mut inner = Command::new(std::env::current_exe().unwrap());
        isolate(&mut inner, &dir);
        inner
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(INSIDE, "1")
            .env(PULSE_PID, pulse_pid)
            .status()
            .unwrap()
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "checks against the private server failed");
}
