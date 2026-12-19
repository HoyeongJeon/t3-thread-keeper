#![cfg(unix)]

mod common;

use common::*;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

fn alive(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A zombie only waits to be reaped; it no longer runs.
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'),
        Err(_) => !Path::new("/proc").exists(),
    }
}

fn read_pids(path: &Path) -> Vec<i32> {
    assert!(wait_for(path, Duration::from_secs(10)), "fake claude did not start");
    fs::read_to_string(path).unwrap().lines().map(|l| l.parse().unwrap()).collect()
}

fn all_gone_within(pids: &[i32], limit: Duration) -> Vec<i32> {
    let end = Instant::now() + limit;
    while pids.iter().any(|&p| alive(p)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<i32> = pids.iter().copied().filter(|&p| alive(p)).collect();
    for &p in &left {
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
    left
}

fn start_lingering(sb: &Sandbox, own_group: bool) -> (Child, Vec<i32>) {
    let pids_file = sb.path("pids.txt");
    let mut cmd = sb.command(
        STREAM_ARGS,
        &[("FAKE_IGNORE_EOF", "1"), ("FAKE_SPAWN_CHILD", "1"), ("FAKE_PIDS_FILE", pids_file.to_str().unwrap())],
    );
    if own_group {
        cmd.process_group(0);
    }
    let child = cmd.spawn().unwrap();
    let pids = read_pids(&pids_file);
    assert_eq!(pids.len(), 2);
    (child, pids)
}

fn exit_status_code(child: &mut Child) -> Option<i32> {
    wait_timeout(child, Duration::from_secs(5))
}

#[test]
fn exit_code_on_signal() {
    let sb = Sandbox::new();
    let pids_file = sb.path("pids.txt");
    let mut child = sb.command(STREAM_ARGS, &[("FAKE_PIDS_FILE", pids_file.to_str().unwrap())]).spawn().unwrap();
    let pids = read_pids(&pids_file);
    unsafe { libc::kill(pids[0], libc::SIGTERM) };
    assert_eq!(exit_status_code(&mut child), Some(143));
}

#[test]
fn sigterm_is_forwarded() {
    let sb = Sandbox::new();
    let (mut child, pids) = start_lingering(&sb, false);
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(exit_status_code(&mut child), Some(143), "wrapper should exit like claude did");
    assert_eq!(all_gone_within(&pids, Duration::from_secs(5)), Vec::<i32>::new());
}

#[test]
fn sigkill_wrapper_cleans_group() {
    let sb = Sandbox::new();
    let (mut child, pids) = start_lingering(&sb, false);
    child.kill().unwrap(); // SIGKILL: no cleanup code runs in the wrapper
    let _ = child.wait();
    assert_eq!(all_gone_within(&pids, Duration::from_secs(5)), Vec::<i32>::new());
}

#[test]
fn watchdog_survives_group_kill() {
    let sb = Sandbox::new();
    let (mut child, pids) = start_lingering(&sb, true);
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
    assert_eq!(all_gone_within(&pids, Duration::from_secs(5)), Vec::<i32>::new());
}

#[test]
fn normal_exit_leaves_no_watchdog() {
    let sb = Sandbox::new();
    let r = run(sb.command(STREAM_ARGS, &[]), b"x\n", Hold::Close);
    assert_eq!(r.code, Some(0));
    let wrapper = sb.wrapper.to_str().unwrap().to_string();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let out = std::process::Command::new("pgrep").args(["-f", &format!("{wrapper} --t3rc-watchdog")]).output();
        let Ok(out) = out else { return }; // no pgrep: nothing to check
        if out.stdout.is_empty() {
            return;
        }
        assert!(Instant::now() < end, "watchdog still running: {}", String::from_utf8_lossy(&out.stdout));
        std::thread::sleep(Duration::from_millis(100));
    }
}
