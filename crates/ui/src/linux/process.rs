//! Process-group guard for external downloaders (the Linux stand-in for a kill-on-close
//! Job Object) and `frame-tools` worker discovery.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use std::os::unix::process::CommandExt;

use rustix::process::{Pid, Signal, kill_process_group};

/// Watchdog script: `read` returns once the last writer of its stdin is gone, then the
/// process group given as `$1` is killed.
const WATCHDOG_SCRIPT: &str = r#"read -r _; kill -s KILL -- "-$1""#;

/// Kills a child's whole process group (the child and everything it spawned) when dropped
/// and also when this process exits or dies without running destructors. The child must
/// have been spawned with `process_group(0)` so that its group id equals its pid.
///
/// The second case is covered by a small `/bin/sh` watchdog holding the read end of a pipe
/// whose only write end this process owns: the kernel closes it on any kind of death.
/// `PR_SET_PDEATHSIG` would not do, as it follows the spawning thread and does not reach
/// grandchildren such as `ffmpeg`.
#[derive(Debug, Default)]
pub(crate) struct ProcessGroupGuard {
    group: AtomicI32,
    watchdog: Mutex<Option<Child>>,
}

impl ProcessGroupGuard {
    /// Creates an empty guard. Never fails; the signature matches the Windows Job Object.
    pub(crate) fn new_kill_on_close() -> Result<Self, String> {
        Ok(Self::default())
    }

    /// Takes ownership of the process group led by `child`.
    pub(crate) fn assign(&self, child: &Child) {
        // Pids 0 and 1 would address our own group or every process; never signal them.
        let Some(group) = i32::try_from(child.id()).ok().filter(|id| *id > 1) else {
            return;
        };
        self.group.store(group, Ordering::Release);
        let watchdog = Command::new("/bin/sh")
            .args(["-c", WATCHDOG_SCRIPT, "frame-ui-watchdog"])
            .arg(group.to_string())
            // Its own group, so terminal signals aimed at the UI do not take it down first.
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match watchdog {
            Ok(watchdog) => {
                if let Ok(mut slot) = self.watchdog.lock() {
                    *slot = Some(watchdog);
                }
            }
            Err(err) => tracing::warn!("failed to start the download watchdog: {err}"),
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(group) = Pid::from_raw(self.group.load(Ordering::Acquire)) {
            let _ = kill_process_group(group, Signal::KILL);
        }
        if let Ok(slot) = self.watchdog.get_mut()
            && let Some(mut watchdog) = slot.take()
        {
            // Kill before `wait`, which would close its stdin and let it fire.
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }
}

/// Removes the `yt-*/tmp-<pid>` staging folders under `downloads` whose download can no
/// longer be running: `<pid>` is gone, or has been reused by a different program.
pub(crate) fn remove_stale_download_folders(downloads: &Path) {
    let Some(own_name) = program_name("self").ok() else {
        return;
    };
    let folders = |dir: &Path| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            // `file_type` does not follow symlinks.
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
    };
    for video in folders(downloads) {
        if !video.file_name().to_string_lossy().starts_with("yt-") {
            continue;
        }
        for stage in folders(&video.path()) {
            let name = stage.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|n| n.strip_prefix("tmp-"))
                .and_then(|digits| digits.parse::<u32>().ok())
                // Exactly what the downloader writes: no sign, no leading zero.
                .filter(|pid| name.to_str() == Some(&format!("tmp-{pid}")))
            else {
                continue;
            };
            if pid == std::process::id() {
                continue;
            }
            let stale = match program_name(&pid.to_string()) {
                Ok(other) => other != own_name,
                Err(err) => err.kind() == std::io::ErrorKind::NotFound,
            };
            if stale && let Err(err) = std::fs::remove_dir_all(stage.path()) {
                tracing::warn!("failed to remove {}: {err}", stage.path().display());
            }
        }
    }
}

/// File name of the program run by process `pid` (or `self`), ignoring the " (deleted)"
/// marker of a replaced binary.
fn program_name(pid: &str) -> std::io::Result<Vec<u8>> {
    use std::os::unix::ffi::OsStringExt;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    let mut name = exe
        .file_name()
        .unwrap_or_default()
        .to_os_string()
        .into_vec();
    if name.ends_with(b" (deleted)") {
        name.truncate(name.len() - b" (deleted)".len());
    }
    Ok(name)
}

/// Locates the `frame-tools` worker next to this executable: `<dir>/bin/frame-tools`, then
/// `<dir>/frame-tools`. The working directory and `PATH` are never searched, so a planted
/// binary cannot be picked up. The result is always absolute; when nothing is installed it is
/// the sibling path, so spawning it fails with a clear error.
pub(crate) fn resolve_worker_executable() -> PathBuf {
    // `/proc/self/exe` is already free of symlinks. Once an upgrade replaces the binary the
    // kernel appends " (deleted)" to the file name only, so the directory stays right
    // (canonicalizing that name would fail).
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    // `current_exe` only fails without `/proc`; name a path that cannot exist.
    find_worker(&dir.unwrap_or_else(|| PathBuf::from("/proc/self/no-executable-dir")))
}

/// [`resolve_worker_executable`] for the executable directory `dir`.
fn find_worker(dir: &Path) -> PathBuf {
    const NAME: &str = "frame-tools";
    let sibling = dir.join(NAME);
    for candidate in [dir.join("bin").join(NAME), sibling.clone()] {
        if candidate.is_file() {
            return candidate;
        }
    }
    // Cargo test binaries live below `target/<profile>/`; development builds only.
    #[cfg(any(test, debug_assertions))]
    for ancestor in dir.ancestors().skip(1).take(5) {
        let candidate = ancestor.join(NAME);
        if candidate.is_file() {
            return candidate;
        }
    }
    sibling
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{Duration, Instant};

    #[test]
    fn worker_is_only_looked_up_beside_the_executable() {
        let root = std::env::temp_dir().join(format!("frame-ui-worker-{}", std::process::id()));
        let dir = root.join("app");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        assert_eq!(find_worker(&dir), dir.join("frame-tools"));
        std::fs::write(dir.join("frame-tools"), "").unwrap();
        assert_eq!(find_worker(&dir), dir.join("frame-tools"));
        std::fs::write(dir.join("bin/frame-tools"), "").unwrap();
        assert_eq!(find_worker(&dir), dir.join("bin/frame-tools"));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(resolve_worker_executable().is_absolute());
    }

    /// Re-run by the next test from a throwaway hard link, which it deletes.
    #[test]
    fn replaced_binary_child() {
        if std::env::var_os("FRAME_UI_REPLACED_BINARY").is_none() {
            return;
        }
        std::fs::remove_file(std::env::current_exe().unwrap()).unwrap();
        println!("worker={}", resolve_worker_executable().display());
    }

    #[test]
    fn worker_is_still_found_after_the_running_binary_is_replaced() {
        let exe = std::env::current_exe().unwrap();
        // Beside the test binary, so that a hard link works.
        let dir = exe.with_file_name(format!("frame-ui-replaced-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::hard_link(&exe, dir.join("frame-ui")).unwrap();
        std::fs::write(dir.join("frame-tools"), "").unwrap();
        let out = Command::new(dir.join("frame-ui"))
            .args([
                "--exact",
                "linux::process::tests::replaced_binary_child",
                "--nocapture",
            ])
            .env("FRAME_UI_REPLACED_BINARY", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let expected = format!("worker={}", dir.join("frame-tools").display());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(text.contains(&expected), "{text}");
    }

    #[test]
    fn only_dead_or_foreign_download_folders_are_removed() {
        let root = std::env::temp_dir().join(format!("frame-ui-stale-{}", std::process::id()));
        let video = root.join("yt-abc");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let mut other_program = Command::new("sleep").arg("30").spawn().unwrap();
        let mut dead = Command::new("true").spawn().unwrap();
        dead.wait().unwrap();
        // Another instance of this binary counts as "our app".
        let mut same_app = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "linux::process::tests::sleeping_child"])
            .env("FRAME_UI_SLEEP", "1")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let stale = [
            format!("tmp-{}", dead.id()),
            format!("tmp-{}", other_program.id()),
        ];
        let kept = [
            format!("tmp-{}", same_app.id()),
            format!("tmp-{}", std::process::id()),
            format!("tmp-0{}", dead.id()),
            format!("tmp-+{}", dead.id()),
            format!("tmp-{}.bak", dead.id()),
            "tmp-".to_string(),
        ];
        for name in stale.iter().chain(&kept) {
            std::fs::create_dir_all(video.join(name)).unwrap();
            std::fs::write(video.join(name).join("media.mp4"), "x").unwrap();
        }
        // Neither symlinks nor folders that are not YouTube downloads are entered.
        let link = video.join(format!("tmp-{}", u32::MAX - 1));
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let foreign = root.join("import-x").join(&stale[0]);
        std::fs::create_dir_all(&foreign).unwrap();

        remove_stale_download_folders(&root);

        for name in &stale {
            assert!(!video.join(name).exists(), "{name}");
        }
        for name in &kept {
            assert!(video.join(name).exists(), "{name}");
        }
        assert!(link.symlink_metadata().is_ok() && outside.exists() && foreign.exists());
        for child in [&mut other_program, &mut same_app] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sleeping_child() {
        if std::env::var_os("FRAME_UI_SLEEP").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    fn dropping_the_guard_kills_grandchildren_holding_the_pipe() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let guard = ProcessGroupGuard::new_kill_on_close().unwrap();
        guard.assign(&child);
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        drop(guard);
        // EOF only arrives once the backgrounded `sleep` (which inherited stdout) is gone.
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        let _ = child.wait();
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
