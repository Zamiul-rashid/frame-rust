//! Worker process hints on Linux: `setpriority(2)` niceness for steady-state rendering and
//! glibc `malloc_trim(3)` after large one-time allocations.
//!
//! Linux keeps the nice value per thread, so every task in `/proc/<pid>/task` is adjusted (new
//! threads inherit their creator's value). Priority is only ever lowered; an unprivileged
//! process could not raise it again anyway.

use std::collections::HashSet;
use std::fs;

use rustix::process::{Pid, getpriority_process, setpriority_process};

/// Niceness standing in for Windows' `BELOW_NORMAL_PRIORITY_CLASS`.
const BELOW_NORMAL_NICE: i32 = 5;

/// Parses the parent PID out of a `/proc/<pid>/stat` line.
fn parse_stat_ppid(stat: &str) -> Option<u32> {
    // The command name is parenthesised and may itself contain spaces or parentheses.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Returns every descendant of `root` in the `(ppid, pid)` edge list.
fn descendants(root: u32, edges: &[(u32, u32)]) -> Vec<u32> {
    let mut seen = HashSet::from([root]);
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for &(ppid, pid) in edges {
            if ppid == parent && seen.insert(pid) {
                found.push(pid);
                frontier.push(pid);
            }
        }
    }
    found
}

/// Reads the `(ppid, pid)` edges of all processes visible in `/proc`.
fn process_edges() -> Vec<(u32, u32)> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            Some((parse_stat_ppid(&stat)?, pid))
        })
        .collect()
}

/// Lowers every thread of `pid` to at least [`BELOW_NORMAL_NICE`].
fn lower_tasks(pid: u32) {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return;
    };
    for tid in tasks
        .filter_map(|task| task.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .filter_map(Pid::from_raw)
    {
        // A thread that exits meanwhile, or one already nicer than the target, is left alone.
        if getpriority_process(Some(tid)).is_ok_and(|nice| nice < BELOW_NORMAL_NICE)
            && let Err(err) = setpriority_process(Some(tid), BELOW_NORMAL_NICE)
        {
            tracing::debug!(error = %err, "could not lower a thread's priority");
        }
    }
}

/// Raises the niceness of all threads of this worker, like Windows' below-normal class.
pub fn lower_process_priority_below_normal() {
    lower_tasks(std::process::id());
}

/// Like [`lower_process_priority_below_normal`], including all descendant processes (the
/// WebKitGTK web and network helpers of a web wallpaper).
pub fn lower_process_tree_priority_below_normal() {
    let own = std::process::id();
    lower_tasks(own);
    for pid in descendants(own, &process_edges()) {
        lower_tasks(pid);
    }
}

/// Returns free heap pages of this process to the kernel (`malloc_trim(0)` on glibc; a no-op
/// with other C libraries).
pub fn trim_process_working_set() {
    #[cfg(target_env = "gnu")]
    {
        // SAFETY: this is the glibc prototype `int malloc_trim(size_t)`.
        unsafe extern "C" {
            safe fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        let _ = malloc_trim(0);
    }
}

/// Same as [`trim_process_working_set`]: another process' heap cannot be trimmed from outside.
pub fn trim_process_tree_working_sets() {
    trim_process_working_set();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_parent_survives_parentheses_in_the_name() {
        assert_eq!(parse_stat_ppid("12 (a) b) S 7 12 12 0"), Some(7));
        assert_eq!(parse_stat_ppid("garbage"), None);
    }

    #[test]
    fn descendants_follow_the_whole_tree_only() {
        let edges = [(1, 2), (2, 3), (3, 4), (1, 5), (4, 2)];
        let mut found = descendants(2, &edges);
        found.sort_unstable();
        assert_eq!(found, [3, 4]);
    }

    #[test]
    fn priority_is_lowered_for_all_threads_and_children_but_never_raised() {
        // Runs in a child process so the test runner keeps its priority.
        if std::env::var_os("FRAME_NICE_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().expect("exe"))
                .args([
                    "--exact",
                    "linux::process::tests::priority_is_lowered_for_all_threads_and_children_but_never_raised",
                ])
                .env("FRAME_NICE_CHILD", "1")
                .status()
                .expect("spawn");
            assert!(status.success());
            return;
        }
        let nice_of = |pid: u32| {
            getpriority_process(Pid::from_raw(i32::try_from(pid).expect("pid"))).expect("nice")
        };
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep");
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            tid_tx.send(rustix::thread::gettid()).expect("send");
            let _ = done_rx.recv();
        });
        let tid = tid_rx.recv().expect("tid");
        let before = nice_of(std::process::id());
        lower_process_tree_priority_below_normal();
        let target = before.max(BELOW_NORMAL_NICE);
        assert_eq!(nice_of(std::process::id()), target);
        assert_eq!(getpriority_process(Some(tid)).expect("nice"), target);
        assert_eq!(nice_of(sleeper.id()), target);
        setpriority_process(Some(tid), 15).expect("renice");
        lower_process_priority_below_normal();
        assert_eq!(getpriority_process(Some(tid)).expect("nice"), 15);
        trim_process_working_set();
        drop(done_tx);
        thread.join().expect("join");
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}
