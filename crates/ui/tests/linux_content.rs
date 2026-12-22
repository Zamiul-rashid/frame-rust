//! Linux end-to-end checks for `frame-ui` content modules: installs land in the folders the
//! library scanner reads.
#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use frame_scene::YouTubeQuality;
use frame_ui::archive::{extract_wallpaper_archive, extract_wallpaper_archive_into};
use frame_ui::catalog::{catalog_install_root, install_catalog_wallpaper, list_free_catalog};
use frame_ui::protocol::{PreviewRegistry, UI_ORIGIN, serve_ui_request};
use frame_ui::sources::{
    ExternalSourceQuery, download_external_wallpaper_with_progress, external_downloads_dir,
    fetch_external_source_page,
};
use frame_ui::updater::check_for_updates;
use frame_ui::workshop::{WorkshopQuery, fetch_workshop_page};
use frame_ui::youtube::{YouTubeDownloadRequest, download_youtube_wallpaper_with_progress};
use zip::write::SimpleFileOptions;

/// Fresh scratch directory under the system temp dir.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("frame-ui-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Re-runs the ignored test `name` of this binary with private XDG directories, because the
/// environment cannot be changed safely inside a multi-threaded test process.
fn run_isolated(name: &str) {
    let root = scratch(name);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env("HOME", &root)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .status()
        .unwrap();
    assert!(status.success());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn archives_differing_only_in_invalid_utf8_get_their_own_folders() {
    use std::os::unix::ffi::OsStrExt;
    let root = scratch("non-utf8");
    let downloads = root.join("downloads");
    let mut folders = Vec::new();
    for name in [&b"caf\xe9.zip"[..], b"caf\xe8.zip", "café.zip".as_bytes()] {
        let path = root.join(std::ffi::OsStr::from_bytes(name));
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("clip.gif", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"GIF89a").unwrap();
        zip.finish().unwrap();
        let done = extract_wallpaper_archive_into(&path, &downloads).unwrap();
        folders.push(done.wallpaper_dir);
    }
    assert!(folders.iter().all(|dir| dir.join("clip.gif").is_file()));
    folders.sort();
    folders.dedup();
    assert_eq!(folders.len(), 3, "{folders:?}");
    // Valid UTF-8 names keep the folder they had: a hash of the path's bytes.
    let utf8 = root.join("café.zip");
    let hash = utf8
        .to_str()
        .unwrap()
        .bytes()
        .fold(0x811c_9dc5_u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
    assert!(folders.iter().any(|d| {
        d.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(&format!("-{hash:08x}"))
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn installs_and_imports_are_found_by_the_library_scanner() {
    run_isolated("isolated_install_and_scan");
}

#[test]
#[ignore = "helper: needs the private XDG environment set by its parent test"]
fn isolated_install_and_scan() {
    let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
    assert_eq!(catalog_install_root(), data.join("frame-rust/catalog"));
    assert_eq!(external_downloads_dir(), data.join("frame-rust/downloads"));

    let id = list_free_catalog(&BTreeSet::new())[0].id.clone();
    let (installed, _) = install_catalog_wallpaper(&id).unwrap();

    let zip_path = data.join("Clip Pack.zip");
    let mut zip = zip::ZipWriter::new(File::create(&zip_path).unwrap());
    zip.start_file("clip.gif", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"GIF89a").unwrap();
    zip.finish().unwrap();
    let imported = extract_wallpaper_archive(&zip_path).unwrap().wallpaper_dir;

    let scan = frame_scene::scan_wallpaper_library(&[], None);
    for dir in [&installed, &imported] {
        let canonical = fs::canonicalize(dir).unwrap();
        assert!(
            scan.entries
                .iter()
                .any(|e| fs::canonicalize(&e.dir).is_ok_and(|d| d == canonical)),
            "{} not scanned (roots {:?})",
            dir.display(),
            scan.scanned_roots
        );
    }
}

/// Generates thumbnails through the custom protocol for the media files in
/// `FRAME_UI_MEDIA_DIR` and writes the JPEGs to `FRAME_UI_THUMB_OUT`. Videos need a built
/// `frame-tools` and the system `libmpv`.
#[test]
#[ignore = "needs local media fixtures; see docs"]
fn thumbnails_from_local_fixtures() {
    let media = PathBuf::from(std::env::var_os("FRAME_UI_MEDIA_DIR").unwrap());
    let out = PathBuf::from(std::env::var_os("FRAME_UI_THUMB_OUT").unwrap());
    let registry = PreviewRegistry::default();
    let files: Vec<PathBuf> = fs::read_dir(media)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let keys = files
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("item_{i}"), p.clone()))
        .collect();
    registry.replace_all(keys);
    for (i, path) in files.iter().enumerate() {
        let request = wry::http::Request::builder()
            .uri(format!("{UI_ORIGIN}/preview/item_{i}?mode=thumb&v=1"))
            .body(Vec::new())
            .unwrap();
        for attempt in ["build", "cached"] {
            let started = std::time::Instant::now();
            let response = serve_ui_request(&registry, "en", &request);
            assert_eq!(response.status(), 200, "{}", path.display());
            assert_eq!(response.headers()["content-type"], "image/jpeg");
            let image = image::load_from_memory(response.body()).unwrap();
            println!(
                "{attempt} {}: {}x{} in {:?}",
                path.display(),
                image.width(),
                image.height(),
                started.elapsed()
            );
        }
        let response = serve_ui_request(&registry, "en", &request);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        fs::write(out.join(format!("{name}.jpg")), response.body()).unwrap();
    }
}

/// Every entry under `root`, asserting there are no symlinks, special files or
/// executable / set-id permission bits.
fn assert_only_plain_files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(meta.is_dir() || meta.is_file(), "{}", path.display());
            if meta.is_dir() {
                pending.push(path);
            } else {
                assert_eq!(meta.permissions().mode() & 0o7111, 0, "{}", path.display());
                found.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    found.sort();
    found
}

/// Names that try to leave the extraction directory.
const HOSTILE_NAMES: [&str; 5] = [
    "../escape.txt",
    "a/../../escape.txt",
    "..\\escape.txt",
    "/tmp/frame-ui-absolute-escape.txt",
    "C:/escape.txt",
];

#[test]
fn hostile_zip_entries_stay_inside_the_extraction_directory() {
    let root = scratch("zip");
    let archive = root.join("bad.zip");
    let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
    let executable = SimpleFileOptions::default().unix_permissions(0o4755);
    for name in HOSTILE_NAMES {
        zip.start_file(name, executable).unwrap();
        zip.write_all(b"evil").unwrap();
    }
    zip.add_symlink("passwd", "/etc/passwd", executable)
        .unwrap();
    zip.start_file("video.mp4", executable).unwrap();
    zip.write_all(b"data").unwrap();
    zip.finish().unwrap();

    let downloads = root.join("downloads");
    let out = extract_wallpaper_archive_into(&archive, &downloads).unwrap();
    assert_eq!(
        assert_only_plain_files(&out.wallpaper_dir),
        ["passwd", "project.json", "video.mp4"]
    );
    // The link became an ordinary file holding its target text.
    assert_eq!(
        fs::read(out.wallpaper_dir.join("passwd")).unwrap(),
        b"/etc/passwd"
    );
    assert_eq!(fs::read_dir(&downloads).unwrap().count(), 1);
    assert!(!root.join("escape.txt").exists());
    assert!(!Path::new("/tmp/frame-ui-absolute-escape.txt").exists());

    // Writing "through" a symlink entry must fail instead of following it.
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let through = root.join("through.zip");
    let mut zip = zip::ZipWriter::new(File::create(&through).unwrap());
    zip.add_symlink("link", outside.to_str().unwrap(), executable)
        .unwrap();
    zip.start_file("link/pwn.mp4", executable).unwrap();
    zip.write_all(b"evil").unwrap();
    zip.finish().unwrap();
    assert!(extract_wallpaper_archive_into(&through, &downloads).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    let many = root.join("many.zip");
    let mut zip = zip::ZipWriter::new(File::create(&many).unwrap());
    for i in 0..5001 {
        zip.start_file(format!("{i}.png"), SimpleFileOptions::default())
            .unwrap();
    }
    zip.finish().unwrap();
    let err = extract_wallpaper_archive_into(&many, &downloads).unwrap_err();
    assert!(err.contains("file count"), "{err}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn hostile_7z_entries_never_escape_the_extraction_directory() {
    let root = scratch("7z");
    let downloads = root.join("downloads");
    for (i, name) in HOSTILE_NAMES.into_iter().enumerate() {
        let archive = root.join(format!("bad{i}.7z"));
        let mut writer = sevenz_rust2::ArchiveWriter::create(&archive).unwrap();
        for entry in [name, "video.mp4"] {
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::new_file(entry),
                    Some(entry.as_bytes()),
                )
                .unwrap();
        }
        writer.finish().unwrap();

        // Either `sevenz-rust2` rejects the whole archive or the entry is skipped.
        match extract_wallpaper_archive_into(&archive, &downloads) {
            Ok(out) => assert_eq!(
                assert_only_plain_files(&out.wallpaper_dir),
                ["project.json", "video.mp4"],
                "{name}"
            ),
            Err(err) => println!("{name}: {err}"),
        }
        assert!(!root.join("escape.txt").exists(), "{name}");
        assert!(!downloads.join("escape.txt").exists(), "{name}");
        assert!(!Path::new("/tmp/frame-ui-absolute-escape.txt").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

/// A solid `.7z` made by the system `7z` with a symlink and an executable inside.
#[test]
#[ignore = "needs the 7z command"]
fn system_7z_archive_with_symlink_extracts_as_plain_files() {
    let root = scratch("sys7z");
    let src = root.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("sub/clip.mp4"), b"data").unwrap();
    fs::write(src.join("run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o4755)).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", src.join("passwd")).unwrap();
    let archive = root.join("sys.7z");
    let status = Command::new("7z")
        .args(["a", "-snl", "-ms=on"])
        .arg(&archive)
        .arg(".")
        .current_dir(&src)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let out = extract_wallpaper_archive_into(&archive, &root.join("downloads")).unwrap();
    assert_eq!(
        assert_only_plain_files(&out.wallpaper_dir),
        ["passwd", "project.json", "run.sh", "sub/clip.mp4"]
    );
    assert_eq!(
        fs::read(out.wallpaper_dir.join("passwd")).unwrap(),
        b"/etc/passwd"
    );
    fs::remove_dir_all(root).unwrap();
}

/// A few live requests to the public services with the product's generic user agent: one
/// listing and one download (so every redirect passes the host allow-list) per provider.
#[test]
#[ignore = "network"]
fn live_services_answer() {
    run_isolated("isolated_live_services");
}

#[test]
#[ignore = "helper: needs the private XDG environment set by its parent test"]
fn isolated_live_services() {
    let none = BTreeSet::new();
    let page = fetch_workshop_page(
        &WorkshopQuery {
            request: 0,
            sort: "trend".into(),
            search: String::new(),
            wallpaper_type: String::new(),
            age_rating: "Everyone".into(),
            required_tags: Vec::new(),
            hide_anime: false,
            page: 1,
        },
        &none,
    );
    println!("workshop: {} items {:?}", page.items.len(), page.error);
    assert!(page.error.is_none() && !page.items.is_empty());

    let update = check_for_updates();
    println!(
        "update: latest={:?} error={:?}",
        update.latest_version, update.error
    );
    assert!(update.error.is_none() && update.msi_url.is_none());

    for source in ["wallhaven", "nasa", "wikimedia"] {
        let result = fetch_external_source_page(
            &ExternalSourceQuery {
                request: 0,
                source: source.into(),
                search: String::new(),
                sort: if source == "wallhaven" {
                    "toplist".into()
                } else {
                    String::new()
                },
                resolution: String::new(),
                hide_anime: false,
                page: 1,
            },
            &none,
        );
        println!("{source}: {} items {:?}", result.items.len(), result.error);
        assert!(result.error.is_none() && !result.items.is_empty());
        // Smallest known size; NASA does not report sizes, so its first item is used.
        let item = result
            .items
            .into_iter()
            .min_by_key(|i| i.file_size_bytes)
            .unwrap();
        println!("  {} {} {}", item.id, item.download_url, item.preview_url);
        let mut last = 0;
        let dir = download_external_wallpaper_with_progress(&item, |p| {
            last = p.downloaded_bytes;
        })
        .unwrap_or_else(|e| panic!("{source}: {e}"));
        let names = assert_only_plain_files(&dir);
        println!("  downloaded {last} bytes: {names:?}");
        assert!(!names.iter().any(|n| n.ends_with(".tmp")));
        assert!(names.iter().any(|n| n.starts_with("preview.")), "preview");
    }
}

/// Stand-in for `yt-dlp`: answers the metadata probe, then "downloads" forever with a child
/// of its own (the role `ffmpeg` plays) and records both pids.
const FAKE_YTDLP: &str = r#"#!/bin/sh
case "$*" in
*--dump-single-json*) echo '{"id":"dQw4w9WgXcQ","title":"Clip","channel":"c","duration":10}' ;;
*) sleep 60 & echo "$$ $!" > "$FAKE_PIDS.tmp"; mv "$FAKE_PIDS.tmp" "$FAKE_PIDS"; wait ;;
esac
"#;

/// Whether `pid` is still a live (not merely unreaped) process.
fn is_running(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(") ")
                .map(|(_, rest)| !rest.starts_with('Z'))
        })
        .unwrap_or(false)
}

#[test]
fn downloader_and_its_children_die_on_cancel_quit_crash_and_kill() {
    for mode in ["cancel", "quit", "crash", "kill"] {
        let root = scratch(&format!("yt-{mode}"));
        let script = root.join("yt-dlp");
        fs::write(&script, FAKE_YTDLP).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let pids = root.join("pids");
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "isolated_download", "--ignored"])
            .env("HOME", &root)
            .env("XDG_DATA_HOME", root.join("data"))
            .env("FRAME_YTDLP_PATH", &script)
            .env("FAKE_PIDS", &pids)
            .env("FAKE_MODE", mode)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_until(|| pids.is_file()), "{mode}: never started");
        let started: Vec<u32> = fs::read_to_string(&pids)
            .unwrap()
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect();
        assert_eq!(started.len(), 2);
        if mode == "kill" {
            helper.kill().unwrap();
        }
        let status = helper.wait().unwrap();
        assert_eq!(
            status.success(),
            matches!(mode, "cancel" | "quit"),
            "{mode}"
        );
        assert!(
            wait_until(|| !started.iter().any(|p| is_running(*p))),
            "{mode}: {started:?} survived"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

/// Polls `done` for up to ten seconds.
fn wait_until(done: impl Fn() -> bool) -> bool {
    (0..400).any(|_| {
        done() || {
            std::thread::sleep(Duration::from_millis(25));
            false
        }
    })
}

#[test]
#[ignore = "helper: needs the private environment set by its parent test"]
fn isolated_download() {
    let mode = std::env::var("FAKE_MODE").unwrap();
    let pids = PathBuf::from(std::env::var_os("FAKE_PIDS").unwrap());
    let cancel = Arc::new(AtomicBool::new(false));
    let request = YouTubeDownloadRequest {
        url: "https://youtu.be/dQw4w9WgXcQ".into(),
        quality: YouTubeQuality::default(),
        include_audio: false,
        apply: false,
    };
    let flag = Arc::clone(&cancel);
    let worker = std::thread::spawn(move || {
        download_youtube_wallpaper_with_progress(&request, &flag, |_| {})
    });
    assert!(wait_until(|| pids.is_file()));
    // Give the guard's watchdog the instant it needs after the spawn.
    std::thread::sleep(Duration::from_millis(200));
    match mode.as_str() {
        "cancel" => {
            cancel.store(true, Ordering::Release);
            assert!(worker.join().unwrap().result.is_err());
        }
        // Exit like the UI's Quit: the download thread is never joined or unwound.
        "quit" => std::process::exit(0),
        "crash" => std::process::abort(),
        _ => std::thread::sleep(Duration::from_secs(60)),
    }
}
