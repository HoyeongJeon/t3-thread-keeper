//! Test stand-in for Claude Code. Driven by environment variables:
//! FAKE_ARGS_FILE   write each argument followed by '\0'
//! FAKE_RC_FILE     append every remote_control request line
//! FAKE_EXIT_CODE   exit code at EOF or on "quit" (default 0)
//! FAKE_IGNORE_EOF  "1": keep running after stdin ends
//! FAKE_TICK_MS     with FAKE_IGNORE_EOF: write "tick" lines at this interval
//! FAKE_SPAWN_CHILD "1": start a child that sleeps forever
//! FAKE_PIDS_FILE   write own pid and the child's pid, one per line
//! FAKE_CSE         bridge_session_id in the remote_control reply (default cse_fake)
//! FAKE_STDERR_TEXT write this to stderr at start
//! FAKE_TURN_MS     a {"type":"user" line starts a turn: assistant line, wait, result line
//! FAKE_HOST_REQUEST_MS  after this many ms, ask the host can_use_tool (host-1) and hook_callback (host-2)
//! FAKE_HOST_REPLY_FILE  append every stdin line that mentions "host-"
//! FAKE_SELF_TURN_MS     after this many ms, run one turn on our own (like a Remote Control message)
//! FAKE_IGNORE_TERM "1": ignore SIGTERM (Unix), like a claude slow to stop
//! FAKE_BG_TASK_MS       after a {"type":"user" turn, report a background task
//!                       that runs this long (then create FAKE_BG_DONE_FILE)
//! Lines are answered like Claude answers control requests; anything else is
//! echoed back unchanged.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

fn sleep_forever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Shaped like real claude: "type" is not the first key, and nested objects
/// have their own "type" before it.
const RESULT: &[u8] = b"{\"duration_api_ms\":12,\"usage\":{\"iterations\":[{\"type\":\"message\"}]},\"subtype\":\"success\",\"type\":\"result\",\"duration_ms\":13}\n";

fn request_id(line: &str) -> String {
    let key = "\"request_id\":\"";
    line.find(key)
        .map(|i| {
            let rest = &line[i + key.len()..];
            rest[..rest.find('"').unwrap_or(rest.len())].to_string()
        })
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--sleep-forever") {
        sleep_forever();
    }
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let exit_code: i32 = env("FAKE_EXIT_CODE").and_then(|v| v.parse().ok()).unwrap_or(0);
    #[cfg(unix)]
    if env("FAKE_IGNORE_TERM").as_deref() == Some("1") {
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    }

    if let Some(path) = env("FAKE_ARGS_FILE") {
        let mut data = Vec::new();
        for a in std::env::args_os().skip(1) {
            data.extend_from_slice(a.to_string_lossy().as_bytes());
            data.push(0);
        }
        std::fs::write(path, data).unwrap();
    }

    #[cfg(windows)]
    if let Some(path) = env("FAKE_RAW_FILE") {
        // The full command line exactly as Windows handed it to us.
        let raw = unsafe {
            let p = windows_sys::Win32::System::Environment::GetCommandLineW();
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        };
        std::fs::write(path, raw).unwrap();
    }

    let mut pids = vec![std::process::id()];
    if env("FAKE_SPAWN_CHILD").as_deref() == Some("1") {
        // Null stdio: the child must not hold our stdout pipe open.
        let child = Command::new(std::env::current_exe().unwrap())
            .arg("--sleep-forever")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        pids.push(child.id());
    }
    if let Some(path) = env("FAKE_PIDS_FILE") {
        let text: String = pids.iter().map(|p| format!("{p}\n")).collect();
        let tmp = format!("{path}.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, path).unwrap();
    }

    if let Some(text) = env("FAKE_STDERR_TEXT") {
        eprintln!("{text}");
    }
    let turn_ms: u64 = env("FAKE_TURN_MS").and_then(|v| v.parse().ok()).unwrap_or(0);

    // Locked per write, so the timed threads below can write too.
    let mut out = std::io::stdout();
    if let Some(ms) = env("FAKE_HOST_REQUEST_MS").and_then(|v| v.parse::<u64>().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            let mut o = std::io::stdout();
            let _ = o.write_all(b"{\"request_id\":\"host-1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"input\":{\"type\":\"x\"}},\"type\":\"control_request\"}\n");
            let _ = o.write_all(b"{\"type\":\"control_request\",\"request_id\":\"host-2\",\"request\":{\"subtype\":\"hook_callback\",\"callback_id\":\"c1\"}}\n");
            let _ = o.flush();
        });
    }
    if let Some(ms) = env("FAKE_SELF_TURN_MS").and_then(|v| v.parse::<u64>().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            let mut o = std::io::stdout();
            let _ = o.write_all(b"{\"type\":\"assistant\",\"message\":\"remote work\"}\n").and_then(|_| o.flush());
            std::thread::sleep(Duration::from_millis(turn_ms));
            let _ = o.write_all(RESULT).and_then(|_| o.flush());
        });
    }
    let mut reader = BufReader::new(std::io::stdin().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        if text.contains("host-") {
            if let Some(path) = env("FAKE_HOST_REPLY_FILE") {
                OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(&line).unwrap();
            }
            continue;
        }
        if line == b"quit\n" {
            std::process::exit(exit_code);
        } else if text.contains("\"subtype\":\"initialize\"") {
            let id = request_id(&text);
            write!(out, "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"{id}\"}}}}\n").unwrap();
        } else if text.contains("\"subtype\":\"remote_control\"") {
            if let Some(path) = env("FAKE_RC_FILE") {
                OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(&line).unwrap();
            }
            let id = request_id(&text);
            let keep = if text.contains("\"keep_session_on_exit\":true") {
                let cse = env("FAKE_CSE").unwrap_or_else(|| "cse_fake".to_string());
                format!(",\"bridge_session_id\":\"{cse}\",\"keeps_session_on_exit\":true")
            } else {
                String::new()
            };
            write!(out, "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"{id}\",\"response\":{{\"session_url\":\"https://example.invalid\"{keep}}}}}}}\n").unwrap();
        } else if text.starts_with("{\"type\":\"user\"") {
            out.write_all(b"{\"type\":\"assistant\",\"message\":\"working\"}\n").unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_millis(turn_ms));
            out.write_all(RESULT).unwrap();
            if let Some(ms) = env("FAKE_BG_TASK_MS").and_then(|v| v.parse::<u64>().ok()) {
                out.write_all(b"{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[{\"task_id\":\"b1\",\"task_type\":\"local_agent\"}]}\n").unwrap();
                let done_file = env("FAKE_BG_DONE_FILE");
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(ms));
                    let mut o = std::io::stdout();
                    let _ = o.write_all(b"{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}\n").and_then(|_| o.flush());
                    if let Some(path) = done_file {
                        std::fs::write(path, "done").unwrap();
                    }
                });
            }
        } else {
            out.write_all(&line).unwrap();
        }
        out.flush().unwrap();
    }
    if env("FAKE_IGNORE_EOF").as_deref() == Some("1") {
        if let Some(ms) = env("FAKE_TICK_MS").and_then(|v| v.parse::<u64>().ok()) {
            // Keep talking like a busy claude; write errors are ignored so we
            // stay alive until someone ends us.
            loop {
                let _ = out.write_all(b"tick\n").and_then(|_| out.flush());
                std::thread::sleep(Duration::from_millis(ms));
            }
        }
        sleep_forever();
    }
    std::process::exit(exit_code);
}
