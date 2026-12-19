#![cfg(windows)]

mod common;

use common::*;
use std::fs;
use std::os::windows::process::CommandExt;
use std::time::{Duration, Instant};

#[test]
fn raw_command_line_arrives_unchanged() {
    let sb = Sandbox::new();
    let raw_file = sb.path("raw.txt");
    let args_file = sb.path("args.txt");
    // A quoted arg without spaces and a double space: re-quoting parsed args
    // would rewrite both, so this proves the raw text is passed as is.
    let tail = r#"--output-format stream-json --input-format stream-json  "--quoted" --settings "{\"fastMode\":false}" "--add-dir=C:\경로 공백""#;
    let mut cmd = sb.command(&[], &[("FAKE_RAW_FILE", raw_file.to_str().unwrap()), ("FAKE_ARGS_FILE", args_file.to_str().unwrap())]);
    cmd.raw_arg(tail);
    let r = run(cmd, b"", Hold::Close);
    assert_eq!(r.code, Some(0));

    let raw = fs::read_to_string(&raw_file).unwrap();
    assert!(raw.ends_with(&format!(" {tail}")), "claude got: {raw}");
    let args: Vec<String> = fs::read_to_string(&args_file).unwrap().split('\0').filter(|s| !s.is_empty()).map(String::from).collect();
    assert!(args.contains(&r#"{"fastMode":false}"#.to_string()), "{args:?}");
    assert!(args.contains(&r"--add-dir=C:\경로 공백".to_string()), "{args:?}");
}

fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[test]
fn killing_wrapper_kills_tree() {
    let sb = Sandbox::new();
    let pids_file = sb.path("pids.txt");
    let mut cmd = sb.command(
        STREAM_ARGS,
        &[("FAKE_IGNORE_EOF", "1"), ("FAKE_SPAWN_CHILD", "1"), ("FAKE_PIDS_FILE", pids_file.to_str().unwrap())],
    );
    let mut wrapper = cmd.spawn().unwrap();
    assert!(wait_for(&pids_file, Duration::from_secs(10)), "fake claude did not start");
    let pids: Vec<u32> = fs::read_to_string(&pids_file).unwrap().lines().map(|l| l.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|&p| alive(p)));

    wrapper.kill().unwrap(); // TerminateProcess: no cleanup code runs in the wrapper
    let _ = wrapper.wait();

    let end = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|&p| alive(p)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| alive(p)).collect();
    for &p in &left {
        let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &p.to_string()]).output();
    }
    assert!(left.is_empty(), "still running after the wrapper was killed: {left:?}");
}
