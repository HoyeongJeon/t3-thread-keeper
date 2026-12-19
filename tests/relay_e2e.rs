mod common;

use common::*;
use std::fs;
use std::time::Duration;

fn expected_prefix() -> &'static str {
    if cfg!(windows) {
        "T3"
    } else if cfg!(target_os = "macos") {
        "T3 Mac"
    } else if fs::read_to_string("/proc/version").unwrap_or_default().to_lowercase().contains("microsoft") {
        "T3 WSL"
    } else {
        "T3 Linux"
    }
}

#[test]
fn injects_once_and_hides_reply() {
    let sb = Sandbox::new();
    let rc = sb.path("rc.txt");
    let cmd = sb.command(STREAM_ARGS, &[("FAKE_RC_FILE", rc.to_str().unwrap())]);
    let mut input = INIT.to_vec();
    input.extend_from_slice(b"hello\n");
    let r = run(cmd, &input, Hold::UntilFile(rc.clone()));

    assert_eq!(r.code, Some(0));
    let mut want = INIT_REPLY.to_vec();
    want.extend_from_slice(b"hello\n");
    assert_eq!(String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&want));

    let sent = fs::read_to_string(&rc).unwrap();
    assert_eq!(sent.lines().count(), 1, "{sent}");
    let name = format!("\"name\":\"{} · my proj\"", expected_prefix());
    assert!(sent.contains(&name), "{sent}");
    assert!(sb.log_text().contains("remote_control response"), "{}", sb.log_text());
}

#[test]
fn bytes_intact_both_ways() {
    let sb = Sandbox::new();
    let input = "한글 줄\n😀 emoji\nwindows\r\nlast without newline".as_bytes();
    let r = run(sb.command(STREAM_ARGS, &[]), input, Hold::Close);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, input);
}

#[test]
fn huge_line_passes_intact() {
    let sb = Sandbox::new();
    let mut input: Vec<u8> = (0..5 * 1024 * 1024).map(|i| b'a' + (i % 26) as u8).collect();
    input.push(b'\n');
    let r = run(sb.command(STREAM_ARGS, &[]), &input, Hold::Close);
    assert_eq!(r.code, Some(0));
    assert!(r.stdout == input, "5 MB line changed (got {} bytes)", r.stdout.len());
}

fn assert_no_injection(sb: &Sandbox, args: &[&str], envs: &[(&str, &str)]) {
    let rc = sb.path("rc.txt");
    let mut all = envs.to_vec();
    let rc_s = rc.to_str().unwrap().to_string();
    all.push(("FAKE_RC_FILE", &rc_s));
    let r = run(sb.command(args, &all), INIT, Hold::Close);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, INIT_REPLY);
    assert!(!rc.exists(), "remote_control was sent for {args:?} {envs:?}");
}

#[test]
fn probe_args_skip() {
    let mut args = STREAM_ARGS.to_vec();
    args.push("--no-session-persistence");
    assert_no_injection(&Sandbox::new(), &args, &[]);
}

#[test]
fn probe_env_skip() {
    assert_no_injection(&Sandbox::new(), STREAM_ARGS, &[("ENABLE_CLAUDEAI_MCP_SERVERS", "false")]);
}

#[test]
fn disabled_file_skip() {
    let sb = Sandbox::new();
    fs::write(sb.wrapper.parent().unwrap().join("disabled"), b"").unwrap();
    assert_no_injection(&sb, STREAM_ARGS, &[]);
}

#[test]
fn non_stream_json_skip() {
    assert_no_injection(&Sandbox::new(), &["--output-format", "json"], &[]);
}

#[test]
fn exit_code_passes_through() {
    let sb = Sandbox::new();
    let r = run(sb.command(STREAM_ARGS, &[("FAKE_EXIT_CODE", "7")]), b"x\n", Hold::Close);
    assert_eq!(r.code, Some(7));
}

#[test]
fn stdin_eof_reaches_claude() {
    let sb = Sandbox::new();
    let r = run(sb.command(STREAM_ARGS, &[]), b"one\n", Hold::Close);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, b"one\n");
    assert!(r.elapsed < Duration::from_secs(5), "{:?}", r.elapsed);
}

#[test]
fn exits_when_claude_exits_with_stdin_open() {
    let sb = Sandbox::new();
    let r = run(sb.command(STREAM_ARGS, &[("FAKE_EXIT_CODE", "3")]), b"quit\n", Hold::Open);
    assert_eq!(r.code, Some(3));
    assert!(r.elapsed < Duration::from_secs(5), "{:?}", r.elapsed);
}

#[test]
fn t3_gone_ends_claude() {
    // T3 crashed or restarted without signalling us: it no longer reads our
    // output. claude must not stay connected to Remote Control.
    let sb = Sandbox::new();
    let pids_file = sb.path("pids.txt");
    let mut child = sb
        .command(
            STREAM_ARGS,
            &[
                ("FAKE_IGNORE_EOF", "1"),
                ("FAKE_TICK_MS", "100"),
                ("FAKE_SPAWN_CHILD", "1"),
                ("FAKE_PIDS_FILE", pids_file.to_str().unwrap()),
            ],
        )
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, b"one\n").unwrap();
    drop(stdin);
    drop(child.stdout.take()); // T3 is gone: nobody reads our output
    assert!(wait_for(&pids_file, Duration::from_secs(10)), "fake claude did not start");
    let pids: Vec<u32> = fs::read_to_string(&pids_file).unwrap().lines().map(|l| l.parse().unwrap()).collect();

    assert!(wait_timeout(&mut child, Duration::from_secs(5)).is_some(), "wrapper kept running after T3 left");
    assert_eq!(left_running_after(&pids, Duration::from_secs(5)), Vec::<u32>::new());
}

#[test]
fn missing_claude_fails_clearly() {
    let sb = Sandbox::new();
    let mut cmd = sb.command(STREAM_ARGS, &[]);
    cmd.env("T3RC_REAL_CLAUDE", sb.path("no-such-claude"));
    let r = run(cmd, b"", Hold::Close);
    assert_eq!(r.code, Some(1));
    assert!(String::from_utf8_lossy(&r.stderr).contains("cannot start"), "{}", String::from_utf8_lossy(&r.stderr));
}
