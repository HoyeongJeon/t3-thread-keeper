mod common;

use common::*;
use std::fs;
use std::time::Duration;

const SECS: fn(u64) -> Duration = Duration::from_secs;

fn rc_lines(path: &std::path::Path) -> Vec<String> {
    fs::read_to_string(path).unwrap_or_default().lines().map(String::from).collect()
}

#[test]
fn keep_mode_relays_like_direct() {
    let sb = Sandbox::new();
    let rc = sb.path("rc.txt");
    let mut live = Live::start(sb.command(RESUME_ARGS, &[("FAKE_RC_FILE", rc.to_str().unwrap())]));
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "no init reply");
    assert!(wait_for(&rc, SECS(10)), "remote_control was not sent");
    live.send(b"hello\n");
    assert!(live.expect("hello", SECS(10)));
    let mut want = INIT_REPLY.to_vec();
    want.extend_from_slice(b"hello\n");
    assert_eq!(String::from_utf8_lossy(&live.got), String::from_utf8_lossy(&want), "our reply leaked or bytes changed");
    let sent = rc_lines(&rc);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"keep_session_on_exit\":true"), "{}", sent[0]);
    assert!(!sent[0].contains("reattach_session_id"), "{}", sent[0]);
    live.close_stdin();
    assert_eq!(live.wait(SECS(10)), Some(0));
    assert!(sb.log_text().contains("remote_control response"), "{}", sb.log_text());
}

#[test]
fn keep_mode_bytes_intact() {
    let sb = Sandbox::new();
    let mut live = Live::start(sb.command(RESUME_ARGS, &[]));
    let mut input = "한글 줄\n😀 emoji\nwindows\r\n".as_bytes().to_vec();
    let big: Vec<u8> = (0..5 * 1024 * 1024).map(|i| b'a' + (i % 26) as u8).collect();
    input.extend_from_slice(&big);
    input.push(b'\n');
    live.send(&input);
    let got = live.read_bytes(input.len(), SECS(30));
    assert!(got == input, "bytes changed (got {} of {} bytes)", got.len(), input.len());
    live.close_stdin();
    let t = std::time::Instant::now();
    let code = live.wait(SECS(10));
    assert_eq!(code, Some(0), "after {:?}; log:\n{}", t.elapsed(), sb.log_text());
}

#[test]
fn keep_mode_passes_exit_code() {
    let sb = Sandbox::new();
    let mut live = Live::start(sb.command(RESUME_ARGS, &[("FAKE_EXIT_CODE", "7")]));
    live.send(b"quit\n");
    assert_eq!(live.wait(SECS(10)), Some(7));
}

#[test]
fn keep_mode_passes_stderr() {
    let sb = Sandbox::new();
    let mut live = Live::start(sb.command(RESUME_ARGS, &[("FAKE_STDERR_TEXT", "boom")]));
    live.send(b"x\n");
    assert!(live.expect("x", SECS(10)));
    live.send(b"quit\n");
    assert_eq!(live.wait(SECS(10)), Some(0));
    let err = live.stderr.join().unwrap();
    assert!(String::from_utf8_lossy(&err).contains("boom"), "stderr={:?} log={}", String::from_utf8_lossy(&err), sb.log_text());
}

fn started_live(sb: &Sandbox, args: &[&str], extra: &[(&str, &str)]) -> (Live, Vec<u32>) {
    let pids_file = sb.path("pids.txt");
    let mut envs = vec![("FAKE_PIDS_FILE", pids_file.to_str().unwrap())];
    envs.extend_from_slice(extra);
    let mut live = Live::start(sb.command_t3(args, &envs));
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "no init reply");
    let pids = read_pids(&pids_file);
    (live, pids)
}

#[test]
fn t3_tree_kill_keeps_claude() {
    let sb = Sandbox::new();
    let (mut live, pids) = started_live(&sb, RESUME_ARGS, &[("FAKE_IGNORE_EOF", "1"), ("FAKE_TICK_MS", "100")]);
    assert!(sb.wait_state(SESSION, "cse", "cse_fake", SECS(10)), "cse not recorded: {:?}", sb.state(SESSION));
    t3_kill(&live.child);
    assert!(live.wait(SECS(2)).is_some(), "wrapper still running after T3 killed it");
    std::thread::sleep(SECS(3));
    assert!(alive(pids[0]), "claude died with the wrapper");
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
}

#[test]
fn stdin_close_keeps_claude() {
    let sb = Sandbox::new();
    let (mut live, pids) = started_live(&sb, RESUME_ARGS, &[]);
    live.close_stdin();
    let code = live.wait(SECS(5));
    assert_eq!(code, Some(0), "log:\n{}", sb.log_text());
    std::thread::sleep(SECS(2));
    assert!(alive(pids[0]), "claude ended when T3 closed stdin");
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
}

#[test]
fn t3_gone_keeps_claude() {
    // T3 stopped reading our output without killing us.
    let sb = Sandbox::new();
    let pids_file = sb.path("pids.txt");
    let mut child = sb
        .command(RESUME_ARGS, &[("FAKE_IGNORE_EOF", "1"), ("FAKE_TICK_MS", "100"), ("FAKE_PIDS_FILE", pids_file.to_str().unwrap())])
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, b"one\n").unwrap();
    drop(child.stdout.take());
    let pids = read_pids(&pids_file);
    assert!(wait_timeout(&mut child, SECS(10)).is_some(), "wrapper kept running after T3 left");
    drop(stdin);
    std::thread::sleep(SECS(2));
    assert!(alive(pids[0]), "claude ended when T3 left");
}

#[test]
fn fresh_session_abandoned_is_not_kept() {
    let sb = Sandbox::new();
    let (mut live, pids) = started_live(&sb, FRESH_ARGS, &[]);
    t3_kill(&live.child);
    assert!(live.wait(SECS(2)).is_some());
    assert_eq!(left_running_after(&pids, SECS(15)), Vec::<u32>::new(), "abandoned fresh session was kept");
}

#[test]
fn fresh_session_after_a_turn_is_kept() {
    let sb = Sandbox::new();
    let (mut live, pids) = started_live(&sb, FRESH_ARGS, &[]);
    live.send(b"{\"type\":\"user\",\"message\":\"hi\"}\n");
    assert!(live.expect("\"type\":\"result\"", SECS(10)));
    t3_kill(&live.child);
    assert!(live.wait(SECS(2)).is_some());
    std::thread::sleep(SECS(3));
    assert!(alive(pids[0]), "session with a finished turn was not kept");
}

#[test]
fn no_session_arg_runs_direct() {
    let sb = Sandbox::new();
    let r = run(sb.command(STREAM_ARGS, &[]), b"one\n", Hold::Close);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, b"one\n");
    assert!(!sb.bin_dir().join("keep").exists(), "keep dir created for a run without a session");
}

#[test]
fn keep_dir_unwritable_falls_back() {
    let sb = Sandbox::new();
    fs::write(sb.bin_dir().join("keep"), b"not a folder").unwrap();
    let rc = sb.path("rc.txt");
    let r = run(sb.command(RESUME_ARGS, &[("FAKE_RC_FILE", rc.to_str().unwrap())]), INIT, Hold::UntilFile(rc.clone()));
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, INIT_REPLY);
    let sent = rc_lines(&rc);
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].contains("keep_session_on_exit"), "direct run must send the v0.1.0 line: {}", sent[0]);
    assert!(sb.log_text().contains("keep mode unavailable"), "{}", sb.log_text());
}

#[test]
fn kept_answers_host_requests() {
    let sb = Sandbox::new();
    let replies = sb.path("host.txt");
    let (live, _pids) = started_live(
        &sb,
        RESUME_ARGS,
        &[("FAKE_HOST_REQUEST_MS", "2500"), ("FAKE_HOST_REPLY_FILE", replies.to_str().unwrap())],
    );
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let end = std::time::Instant::now() + SECS(10);
    while rc_lines(&replies).len() < 2 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let got = rc_lines(&replies);
    assert_eq!(
        got,
        vec![
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"host-1\",\"response\":{\"behavior\":\"deny\",\"message\":\"T3 is not attached\"}}}".to_string(),
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"host-2\",\"error\":\"T3 is not attached\"}}".to_string(),
        ]
    );
}

/// claude asked T3 something, T3 answered one request and then died before
/// answering the other: the keeper answers the open one, exactly once.
#[test]
fn requests_left_open_by_t3_get_answered() {
    let sb = Sandbox::new();
    let replies = sb.path("host.txt");
    let (mut live, _pids) = started_live(
        &sb,
        RESUME_ARGS,
        &[("FAKE_HOST_REQUEST_MS", "300"), ("FAKE_HOST_REPLY_FILE", replies.to_str().unwrap())],
    );
    assert!(live.expect("host-2", SECS(10)), "T3 never saw the requests");
    let t3_answer = "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"host-1\",\"response\":{\"behavior\":\"allow\"}}}";
    live.send(format!("{t3_answer}\n").as_bytes());
    assert!(wait_for_lines(&replies, 1, SECS(5)), "T3's answer did not reach claude");
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    wait_for_lines(&replies, 2, SECS(5));
    std::thread::sleep(Duration::from_millis(500)); // a duplicate would show up by now
    assert_eq!(
        rc_lines(&replies),
        vec![
            t3_answer.to_string(),
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"host-2\",\"error\":\"T3 is not attached\"}}".to_string(),
        ]
    );
}

fn wait_for_lines(path: &std::path::Path, n: usize, timeout: Duration) -> bool {
    let end = std::time::Instant::now() + timeout;
    while rc_lines(path).len() < n {
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[test]
fn kept_tracks_busy() {
    let sb = Sandbox::new();
    let (live, _pids) =
        started_live(&sb, RESUME_ARGS, &[("FAKE_SELF_TURN_MS", "1500"), ("FAKE_TURN_MS", "2000")]);
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    assert!(sb.wait_state(SESSION, "busy", "true", SECS(5)), "turn not seen: {:?}", sb.state(SESSION));
    assert!(sb.wait_state(SESSION, "busy", "false", SECS(5)), "turn end not seen: {:?}", sb.state(SESSION));
    assert!(sb.log_text().contains("turn end"), "{}", sb.log_text());
}

/// Starts a wrapper for SESSION with its own pids/rc files; returns it after
/// T3's initialize has been answered.
fn open_run(sb: &Sandbox, tag: &str, extra: &[(&str, &str)]) -> (Live, std::path::PathBuf, std::path::PathBuf) {
    let pids = sb.path(&format!("pids-{tag}.txt"));
    let rc = sb.path(&format!("rc-{tag}.txt"));
    let mut envs = vec![("FAKE_PIDS_FILE", pids.to_str().unwrap()), ("FAKE_RC_FILE", rc.to_str().unwrap())];
    envs.extend_from_slice(extra);
    let live = Live::start(sb.command_t3(RESUME_ARGS, &envs));
    (live, pids, rc)
}

fn keep_first_run(sb: &Sandbox, extra: &[(&str, &str)]) -> Vec<u32> {
    let mut envs = vec![("FAKE_CSE", "cse_A")];
    envs.extend_from_slice(extra);
    let (mut live, pids, _) = open_run(sb, "1", &envs);
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "run 1: no init reply");
    assert!(sb.wait_state(SESSION, "cse", "cse_A", SECS(10)), "{:?}", sb.state(SESSION));
    t3_kill(&live.child);
    assert!(live.wait(SECS(5)).is_some());
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    read_pids(&pids)
}

#[test]
fn reopen_hands_back_with_same_cse() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    let (mut live, pids2, rc2) = open_run(&sb, "2", &[]);
    let second = read_pids(&pids2);
    assert!(!alive(first[0]), "old claude still running when the new one started");
    assert_ne!(first[0], second[0]);
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "run 2: no init reply\n{}", sb.log_text());
    assert!(wait_for_lines(&rc2, 1, SECS(10)));
    let sent = rc_lines(&rc2);
    assert!(sent[0].contains("\"reattach_session_id\":\"cse_A\""), "{}", sent[0]);
    assert!(alive(second[0]));
}

#[test]
fn handback_waits_for_turn() {
    let sb = Sandbox::new();
    keep_first_run(&sb, &[("FAKE_SELF_TURN_MS", "1500"), ("FAKE_TURN_MS", "3000")]);
    assert!(sb.wait_state(SESSION, "busy", "true", SECS(10)), "{:?}", sb.state(SESSION));
    let (mut live, _p, _r) = open_run(&sb, "2", &[]);
    live.send(INIT);
    assert!(live.expect("init-1", SECS(20)), "run 2: no init reply\n{}", sb.log_text());
    let log = sb.log_text();
    let turn_end = log.find("turn end").expect("turn end logged");
    let handed = log.find("handed back").expect("handback logged");
    assert!(turn_end < handed, "handed back before the turn ended:\n{log}");
}

#[test]
fn handback_cancelled_when_requester_dies() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[("FAKE_SELF_TURN_MS", "1000"), ("FAKE_TURN_MS", "4000")]);
    assert!(sb.wait_state(SESSION, "busy", "true", SECS(10)), "{:?}", sb.state(SESSION));
    let (mut live, _p, _r) = open_run(&sb, "2", &[]);
    assert!(sb.wait_state(SESSION, "phase", "handing-back", SECS(10)), "{:?}", sb.state(SESSION));
    t3_kill(&live.child);
    assert!(live.wait(SECS(5)).is_some());
    assert!(sb.wait_state(SESSION, "busy", "false", SECS(10)), "{:?}", sb.state(SESSION));
    std::thread::sleep(SECS(1));
    assert!(alive(first[0]), "kept claude ended although nobody took it over");
    assert_eq!(sb.state_field(SESSION, "phase").as_deref(), Some("kept"));
    assert!(sb.log_text().contains("handback cancelled"), "{}", sb.log_text());
}

#[test]
fn unresponsive_keeper_is_replaced() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    // A keeper that does not answer: point its state at a closed port.
    let path = sb.bin_dir().join("keep").join(format!("{SESSION}.state"));
    let text = fs::read_to_string(&path).unwrap();
    let text: String = text.lines().map(|l| if l.starts_with("port=") { "port=1\n".to_string() } else { format!("{l}\n") }).collect();
    fs::write(&path, text).unwrap();
    let (mut live, pids2, _r) = open_run(&sb, "2", &[("T3RC_RETRY_MS", "1000")]);
    let second = read_pids(&pids2);
    assert!(!alive(first[0]), "two claudes for one session");
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "{}", sb.log_text());
    assert!(alive(second[0]));
}

/// A keeper that accepts the connection and then says nothing (hung).
#[test]
fn silent_keeper_is_replaced() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for c in silent.incoming().flatten() {
            held.push(c);
        }
    });
    let path = sb.bin_dir().join("keep").join(format!("{SESSION}.state"));
    let text = fs::read_to_string(&path).unwrap();
    let text: String =
        text.lines().map(|l| if l.starts_with("port=") { format!("port={port}\n") } else { format!("{l}\n") }).collect();
    fs::write(&path, text).unwrap();
    let (mut live, pids2, _r) = open_run(&sb, "2", &[("T3RC_RETRY_MS", "1000")]);
    let second = wait_pids(&pids2, SECS(20));
    assert!(!second.is_empty(), "no new claude: the wrapper is stuck on the silent keeper\n{}", sb.log_text());
    assert!(!alive(first[0]), "two claudes for one session");
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "{}", sb.log_text());
}

/// A Remote Control turn longer than the retry window: the reopening wrapper waits for
/// it and does not take the busy keeper for a dead one.
#[test]
fn long_turn_is_not_mistaken_for_a_hang() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[("FAKE_SELF_TURN_MS", "500"), ("FAKE_TURN_MS", "4000")]);
    assert!(sb.wait_state(SESSION, "busy", "true", SECS(5)), "{:?}", sb.state(SESSION));
    let (mut live, pids2, _r) = open_run(&sb, "2", &[("T3RC_RETRY_MS", "1000")]);
    let second = wait_pids(&pids2, SECS(20));
    assert!(!second.is_empty(), "{}", sb.log_text());
    let log = sb.log_text();
    assert!(!log.contains("does not answer"), "busy keeper treated as hung:\n{log}");
    assert!(log.contains("handed back"), "{log}");
    assert!(!alive(first[0]));
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "{}", sb.log_text());
}

/// Claude left a background agent running after its turn: reopening waits for
/// it instead of killing it.
#[test]
fn handback_waits_for_background_work() {
    let sb = Sandbox::new();
    let done = sb.path("bg-done.txt");
    let (mut live, pids) = started_live(
        &sb,
        RESUME_ARGS,
        &[("FAKE_BG_TASK_MS", "3000"), ("FAKE_BG_DONE_FILE", done.to_str().unwrap())],
    );
    live.send(b"{\"type\":\"user\",\"message\":\"start a background agent\"}\n");
    assert!(live.expect("background_tasks_changed", SECS(10)), "no task reported");
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let (mut live2, pids2, _r) = open_run(&sb, "2", &[]);
    let second = wait_pids(&pids2, SECS(30));
    assert!(!second.is_empty(), "{}", sb.log_text());
    assert!(done.exists(), "the background task was killed by the reopen\n{}", sb.log_text());
    assert!(!alive(pids[0]));
    live2.send(INIT);
    assert!(live2.expect("init-1", SECS(10)), "{}", sb.log_text());
}

/// Background work that never ends (a dev server) must not keep the thread
/// from opening: the wait for it is bounded.
#[test]
fn endless_background_work_does_not_block_reopen() {
    let sb = Sandbox::new();
    // The keeper reads the bound, so it goes to the run that starts the keeper.
    let (mut live, _pids) =
        started_live(&sb, RESUME_ARGS, &[("FAKE_BG_TASK_MS", "600000"), ("T3RC_TASK_WAIT_MS", "1500")]);
    live.send(b"{\"type\":\"user\",\"message\":\"start a dev server\"}\n");
    assert!(live.expect("background_tasks_changed", SECS(10)), "no task reported");
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let (mut live2, pids2, _r) = open_run(&sb, "2", &[]);
    let second = wait_pids(&pids2, SECS(15));
    assert!(!second.is_empty(), "reopen blocked by endless background work\n{}", sb.log_text());
    live2.send(INIT);
    assert!(live2.expect("init-1", SECS(10)), "{}", sb.log_text());
}

/// T3 gives up on a slow reopen and tries again later: the bound on waiting
/// for background work counts from the first try, not from each one.
#[test]
fn background_wait_bound_survives_abandoned_reopens() {
    let sb = Sandbox::new();
    let (mut live, _pids) =
        started_live(&sb, RESUME_ARGS, &[("FAKE_BG_TASK_MS", "600000"), ("T3RC_TASK_WAIT_MS", "3000")]);
    live.send(b"{\"type\":\"user\",\"message\":\"start a dev server\"}\n");
    assert!(live.expect("background_tasks_changed", SECS(10)), "no task reported");
    t3_kill(&live.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let (gave_up, _p, _r) = open_run(&sb, "2", &[]);
    std::thread::sleep(Duration::from_millis(2500));
    t3_kill(&gave_up.child);
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let asked = std::time::Instant::now();
    let (mut live3, pids3, _r) = open_run(&sb, "3", &[]);
    let third = wait_pids(&pids3, SECS(15));
    assert!(!third.is_empty(), "{}", sb.log_text());
    assert!(
        asked.elapsed() < Duration::from_millis(2000),
        "the second try waited the whole bound again: {:?}\n{}",
        asked.elapsed(),
        sb.log_text()
    );
    live3.send(INIT);
    assert!(live3.expect("init-1", SECS(10)), "{}", sb.log_text());
}

fn wait_pids(path: &std::path::Path, timeout: Duration) -> Vec<u32> {
    let end = std::time::Instant::now() + timeout;
    while !path.exists() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    if path.exists() { read_pids(path) } else { Vec::new() }
}

/// The keeper comes up after the wrapper stopped waiting for it: the wrapper
/// may run claude directly only if no keeper ever starts one.
#[test]
fn late_keeper_never_makes_a_second_claude() {
    let sb = Sandbox::new();
    let (mut live, _pids, _r) =
        open_run(&sb, "1", &[("T3RC_LAUNCH_WAIT_MS", "200"), ("T3RC_KEEPER_START_DELAY_MS", "1500")]);
    live.send(INIT);
    let answered = live.expect("init-1", SECS(10));
    std::thread::sleep(SECS(4));
    let log = sb.log_text();
    assert!(log.contains("running directly"), "{log}");
    assert!(log.contains("not starting claude"), "the late keeper was not stopped:\n{log}");
    {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(sb.bin_dir().join("keep").join(format!("{SESSION}.lock")))
            .unwrap();
        assert!(lock.try_lock().is_ok(), "a keeper runs claude beside the direct one:\n{log}");
        assert!(answered, "{log}");
    }
}

/// An old claude slow to stop is gone before the new one starts.
#[test]
fn handback_never_overlaps_two_claudes() {
    let sb = Sandbox::new();
    let first = keep_first_run(
        &sb,
        &[("FAKE_IGNORE_EOF", "1"), ("FAKE_IGNORE_TERM", "1"), ("T3RC_END_GRACE_MS", "300")],
    );
    let (mut live, pids2, _r) = open_run(&sb, "2", &[]);
    let second = wait_pids(&pids2, SECS(30));
    assert!(!second.is_empty(), "{}", sb.log_text());
    assert!(!alive(first[0]), "old claude still running when the new one started\n{}", sb.log_text());
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "{}", sb.log_text());
}

#[test]
fn concurrent_wrappers_one_claude() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    let (mut a, pa, _) = open_run(&sb, "a", &[]);
    let (mut b, pb, _) = open_run(&sb, "b", &[]);
    a.send(INIT);
    b.send(INIT);
    let pa = read_pids(&pa);
    let pb = read_pids(&pb);
    std::thread::sleep(SECS(3));
    let alive_now: Vec<u32> = [first[0], pa[0], pb[0]].into_iter().filter(|&p| alive(p)).collect();
    assert_eq!(alive_now.len(), 1, "claudes alive: {alive_now:?}\n{}", sb.log_text());
    let _ = (a.wait(SECS(0)), b.wait(SECS(0)));
}

#[test]
fn keeper_kill_ends_claude() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[("FAKE_SPAWN_CHILD", "1")]);
    assert_eq!(first.len(), 2);
    let keeper: u32 = sb.state_field(SESSION, "keeper_pid").unwrap().parse().unwrap();
    left_running_after(&[keeper], Duration::from_millis(0));
    assert_eq!(left_running_after(&first, SECS(5)), Vec::<u32>::new(), "claude outlived its keeper");
}

fn make_t3_db(path: &std::path::Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, payload_json TEXT NOT NULL);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, archived_at TEXT, deleted_at TEXT);",
    )
    .unwrap();
    c.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('p1', 't1', ?1)",
        [format!("{{\"nativeThreadRef\":{{\"nativeId\":\"{SESSION}\"}}}}")],
    )
    .unwrap();
    c.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t1', NULL, NULL)", []).unwrap();
    c
}

#[test]
fn deleted_thread_ends_session() {
    let sb = Sandbox::new();
    let db = sb.path("statev2.sqlite");
    let conn = make_t3_db(&db);
    let db_s = db.to_str().unwrap().to_string();
    let first = keep_first_run(&sb, &[("T3RC_T3_DB", &db_s), ("T3RC_DB_POLL_MS", "300")]);
    std::thread::sleep(SECS(1));
    assert!(alive(first[0]), "ended while the thread is live\n{}", sb.log_text());
    conn.execute("UPDATE orchestration_v2_projection_threads SET deleted_at = '2026-12-17T00:00:00Z'", []).unwrap();
    assert_eq!(left_running_after(&first, SECS(8)), Vec::<u32>::new(), "{}", sb.log_text());
    let rc = rc_lines(&sb.path("rc-1.txt"));
    assert!(rc.iter().any(|l| l.contains("\"enabled\":false")), "claude.ai session not closed: {rc:?}");
    let end = std::time::Instant::now() + SECS(5);
    while sb.state(SESSION).is_some() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(sb.state(SESSION).is_none(), "state left behind: {:?}", sb.state(SESSION));
}

#[test]
fn store_unknown_never_ends() {
    for kind in ["missing", "no-tables"] {
        let sb = Sandbox::new();
        let db = sb.path("statev2.sqlite");
        if kind == "no-tables" {
            rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE x (a TEXT);").unwrap();
        }
        let db_s = db.to_str().unwrap().to_string();
        let first = keep_first_run(&sb, &[("T3RC_T3_DB", &db_s), ("T3RC_DB_POLL_MS", "200")]);
        std::thread::sleep(SECS(2));
        assert!(alive(first[0]), "{kind}: ended without knowing\n{}", sb.log_text());
    }
}

#[test]
fn stop_command() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    let list = std::process::Command::new(&sb.wrapper).arg("--t3rc-list").output().unwrap();
    let text = String::from_utf8_lossy(&list.stdout).into_owned();
    assert_eq!(list.status.code(), Some(0));
    assert!(text.contains(SESSION) && text.contains("kept"), "{text}");
    let stop = std::process::Command::new(&sb.wrapper).args(["--t3rc-stop", "all", "--now"]).output().unwrap();
    assert_eq!(stop.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&stop.stdout).contains(&format!("stopped {SESSION}")), "{}", String::from_utf8_lossy(&stop.stdout));
    assert_eq!(left_running_after(&first, SECS(5)), Vec::<u32>::new());
    let list = std::process::Command::new(&sb.wrapper).arg("--t3rc-list").output().unwrap();
    assert!(!String::from_utf8_lossy(&list.stdout).contains(SESSION));
    let again = std::process::Command::new(&sb.wrapper).args(["--t3rc-stop", SESSION]).output().unwrap();
    assert!(String::from_utf8_lossy(&again.stdout).contains(&format!("not running {SESSION}")));
}

#[test]
fn keep_disabled_hands_back_then_direct() {
    let sb = Sandbox::new();
    let first = keep_first_run(&sb, &[]);
    fs::write(sb.bin_dir().join("keep-disabled"), b"").unwrap();
    let (mut live, pids2, rc2) = open_run(&sb, "2", &[]);
    let second = read_pids(&pids2);
    assert!(!alive(first[0]), "kept claude still running next to the direct one");
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "{}", sb.log_text());
    // The file appears before its line is written: wait for the line.
    assert!(wait_for_lines(&rc2, 1, SECS(10)));
    let sent = rc_lines(&rc2);
    assert!(!sent[0].contains("keep_session_on_exit"), "not a direct run: {}", sent[0]);
    assert!(alive(second[0]));
    assert_eq!(sb.state_field(SESSION, "phase").as_deref(), Some("ended"), "no new keeper may start");
}

/// Whether a systemd user manager can make scopes here (WSL with systemd,
/// most Linux desktops). CI runners usually have none.
#[cfg(target_os = "linux")]
fn systemd_user_scopes() -> bool {
    std::process::Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs `cmd` the way T3 on WSL does: inside a transient systemd user scope.
#[cfg(target_os = "linux")]
fn in_scope(cmd: std::process::Command, unit: &str) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new("systemd-run");
    c.args(["--user", "--scope", "--quiet", &format!("--unit={unit}"), "--"]).arg(cmd.get_program()).args(cmd.get_args());
    for (k, v) in cmd.get_envs() {
        match v {
            Some(v) => c.env(k, v),
            None => c.env_remove(k),
        };
    }
    if let Some(d) = cmd.get_current_dir() {
        c.current_dir(d);
    }
    c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    c.process_group(0);
    c
}

#[cfg(target_os = "linux")]
#[test]
fn keeper_outlives_t3s_systemd_scope() {
    // T3 on WSL starts each claude in a systemd user scope and stops the
    // scope when it lets go, which kills everything still inside it.
    if !systemd_user_scopes() {
        eprintln!("skipped: no systemd user manager");
        return;
    }
    let sb = Sandbox::new();
    let unit = format!("t3rc-test-{}.scope", std::process::id());
    let pids_file = sb.path("pids.txt");
    let envs = [("FAKE_IGNORE_EOF", "1"), ("FAKE_TICK_MS", "100"), ("FAKE_PIDS_FILE", pids_file.to_str().unwrap())];
    let mut live = Live::start(in_scope(sb.command(RESUME_ARGS, &envs), &unit));
    live.send(INIT);
    assert!(live.expect("init-1", SECS(10)), "no init reply");
    let pids = read_pids(&pids_file);
    assert!(sb.wait_state(SESSION, "cse", "cse_fake", SECS(10)), "{:?}", sb.state(SESSION));
    let keeper: u32 = sb.state_field(SESSION, "keeper_pid").unwrap().parse().unwrap();
    t3_kill(&live.child);
    assert!(live.wait(SECS(2)).is_some(), "wrapper still running after T3 killed it");
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
    let _ = std::process::Command::new("systemctl").args(["--user", "stop", &unit]).output();
    std::thread::sleep(SECS(2));
    assert!(alive(keeper), "keeper died with T3's scope\nlog:\n{}", sb.log_text());
    assert!(alive(pids[0]), "claude died with T3's scope\nlog:\n{}", sb.log_text());
}

/// Whether `pid` was started with `entry` (`NAME=value`) in its environment,
/// read the way T3 reads it.
#[cfg(unix)]
fn started_with_env(pid: u32, entry: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        env.split(|b| *b == 0).any(|e| e == entry.as_bytes())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new("ps").args(["-E", "-ww", "-o", "command=", "-p", &pid.to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).split_whitespace().any(|w| w == entry)
    }
}

#[cfg(unix)]
#[test]
fn keeper_outlives_t3s_marker_sweep() {
    // Without a systemd scope (macOS, some Linux) T3 marks each claude's
    // environment and, when it lets go, SIGKILLs every process that has the
    // mark, wherever it sits in the process tree.
    let sb = Sandbox::new();
    let mark = "T3CODE_CLAUDE_CLI=0f0f-test";
    let (mut live, pids) = started_live(
        &sb,
        RESUME_ARGS,
        &[("FAKE_IGNORE_EOF", "1"), ("FAKE_TICK_MS", "100"), ("T3CODE_CLAUDE_CLI", "0f0f-test")],
    );
    assert!(sb.wait_state(SESSION, "cse", "cse_fake", SECS(10)), "{:?}", sb.state(SESSION));
    let keeper: u32 = sb.state_field(SESSION, "keeper_pid").unwrap().parse().unwrap();
    assert!(started_with_env(live.child.id(), mark), "the check cannot see the mark on the wrapper");
    t3_kill(&live.child);
    assert!(live.wait(SECS(2)).is_some(), "wrapper still running after T3 killed it");
    for pid in [keeper, pids[0]] {
        if started_with_env(pid, mark) {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
    std::thread::sleep(SECS(2));
    assert!(alive(keeper), "the keeper carries T3's mark and was swept");
    assert!(alive(pids[0]), "claude carries T3's mark and was swept");
    assert!(sb.wait_state(SESSION, "phase", "kept", SECS(5)), "{:?}", sb.state(SESSION));
}

#[cfg(unix)]
#[test]
fn keeper_is_never_seen_below_the_wrapper() {
    // T3 also lists the wrapper's descendants about once a second and kills
    // whatever it ever saw there. The launcher is slowed down so that a
    // keeper started directly by it would be seen.
    let sb = Sandbox::new();
    let live = Live::start(sb.command_t3(RESUME_ARGS, &[("T3RC_LAUNCHER_LINGER_MS", "500")]));
    let wrapper = live.child.id();
    let mut seen = std::collections::HashSet::new();
    let until = std::time::Instant::now() + SECS(10);
    let mut attached = None;
    while std::time::Instant::now() < until && attached.is_none_or(|t: std::time::Instant| t.elapsed() < Duration::from_millis(700)) {
        let out = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output().unwrap();
        let parents: std::collections::HashMap<u32, u32> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace().map(|x| x.parse().ok());
                Some((w.next()??, w.next()??))
            })
            .collect();
        for &pid in parents.keys() {
            let mut p = pid;
            while let Some(&up) = parents.get(&p) {
                if up == wrapper {
                    seen.insert(pid);
                    break;
                }
                if up <= 1 || up == p {
                    break;
                }
                p = up;
            }
        }
        if attached.is_none() && sb.state_field(SESSION, "phase").as_deref() == Some("attached") {
            attached = Some(std::time::Instant::now());
        }
    }
    assert!(attached.is_some(), "never attached\nlog:\n{}", sb.log_text());
    assert!(!seen.is_empty(), "the check never saw the launcher, so it proves nothing");
    let keeper: u32 = sb.state_field(SESSION, "keeper_pid").unwrap().parse().unwrap();
    assert!(!seen.contains(&keeper), "the keeper was visible below the wrapper");
}
