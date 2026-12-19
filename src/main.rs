//! T3 Code runs Claude Code through the Agent SDK and never sends the SDK's
//! "remote_control" request, so its threads never show up in claude.ai/code or
//! the Claude app. This wrapper sits where T3 expects the claude binary, passes
//! everything through untouched, and sends that one request after T3's own
//! "initialize" has been answered.
//!
//! Gotchas:
//! - "remote_control" is an internal SDK request, not a documented option. If a
//!   Claude Code update changes it, the request fails and the session simply
//!   runs without Remote Control (fail open).
//! - Files next to the executable: `disabled` turns injection off,
//!   `real-claude.txt` names the real claude, `logs/` holds the log.

mod decide;
mod keep;
mod locate;
mod log;
mod platform;
mod relay;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use log::Logger;
use relay::Shared;

fn main() {
    match std::env::args_os().nth(1) {
        Some(a) if a == "--t3rc-watchdog" => std::process::exit(platform::watchdog_main()),
        Some(a) if a == "--t3rc-launch" => std::process::exit(keep::launch::launcher_main()),
        Some(a) if a == "--t3rc-launch-detached" => std::process::exit(keep::launch::detached_launcher_main()),
        Some(a) if a == "--t3rc-keeper" => std::process::exit(keep::keeper::keeper_main()),
        Some(a) if a == "--t3rc-list" => std::process::exit(keep::cli::list_main(&exe_paths().1)),
        Some(a) if a == "--t3rc-stop" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            std::process::exit(keep::cli::stop_main(&exe_paths().1, &rest))
        }
        _ => {}
    }
    std::process::exit(run());
}

fn exe_paths() -> (PathBuf, PathBuf) {
    let exe = std::env::current_exe().unwrap_or_default();
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    (exe, dir)
}

fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn run() -> i32 {
    let pid = std::process::id();
    let (self_exe, exe_dir) = exe_paths();
    let exe_for_keep = self_exe.clone();
    let logger = Logger::new(&exe_dir);
    let args = platform::args_for_log();
    let mcp = std::env::var("ENABLE_CLAUDEAI_MCP_SERVERS").ok();
    let d = decide::decide(&args, mcp.as_deref(), exe_dir.join("disabled").exists());
    let cwd = std::env::current_dir().unwrap_or_default();

    let ctx = locate::LocateCtx {
        env_override: std::env::var_os("T3RC_REAL_CLAUDE"),
        exe_dir: exe_dir.clone(),
        path_var: std::env::var_os("PATH"),
        home: home_dir(),
        self_exe,
    };
    let real = match locate::find_real_claude(&ctx) {
        Ok(p) => p,
        Err(reason) => {
            logger.log(&format!("start pid={pid} cannot start claude: {reason}"));
            eprintln!("t3-thread-keeper: cannot start claude: {reason}");
            return 1;
        }
    };

    logger.log(&format!(
        "start pid={pid} inject={} streamJson={} probe={} disabled={} cwd={} real={} args={}",
        d.inject,
        d.stream_json,
        d.probe,
        d.disabled,
        cwd.display(),
        real.display(),
        relay::truncate(&args, 600)
    ));

    // Keep mode: a keeper outside T3's process tree holds claude, so the
    // session survives T3 closing it. Falls back to the direct run below.
    let arg_list: Vec<String> = std::env::args().skip(1).collect();
    if let Some(session) = decide::session_arg(&arg_list).filter(|_| d.inject) {
        if exe_dir.join("keep-disabled").exists() {
            logger.log("keep mode off (keep-disabled)");
            if !keep::client::release_for_direct(&exe_dir, &session.id, &logger) {
                logger.log("keep: the old keeper could not be ended; not starting claude");
                eprintln!("t3-thread-keeper: an earlier claude for this session could not be stopped");
                return 1;
            }
        } else {
            let run = keep::client::KeptRun {
                exe: exe_for_keep,
                exe_dir: exe_dir.clone(),
                real: real.clone(),
                cwd: cwd.clone(),
                session,
                name: relay::session_name(relay::machine_prefix(), &cwd),
                args: platform::current_args(),
                log: &logger,
            };
            if let Some(code) = keep::client::run_kept(&run) {
                logger.log(&format!("exit pid={pid} code={code} (keep mode)"));
                return code;
            }
        }
    }

    let mut child = match platform::spawn_claude(&real) {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("failed to start {}: {e}", real.display()));
            eprintln!("t3-thread-keeper: cannot start {}: {e}", real.display());
            return 1;
        }
    };
    platform::after_spawn(&child, &logger);

    let shared = Arc::new(Shared::new(child.stdin.take().expect("piped stdin")));
    let child_out = child.stdout.take().expect("piped stdout");

    let pump_shared = Arc::clone(&shared);
    // Detached on purpose: it may block reading T3's stdin after claude exits.
    std::thread::spawn(move || relay::pump_stdin(std::io::stdin(), &pump_shared));

    let name = d.inject.then(|| relay::session_name(relay::machine_prefix(), &cwd));
    let mut out = std::io::stdout();
    let t3_gone = relay::pump_stdout(child_out, &mut out, &shared, name.as_deref(), &|m| logger.log(m));
    if t3_gone {
        // T3 crashed or restarted without signalling us. Left alone, claude
        // could stay connected to Remote Control with nobody watching in T3.
        logger.log(&format!("exit pid={pid}: T3 stopped reading output, ending claude"));
        platform::end_claude(&mut child);
        return 1;
    }

    let code = match child.wait() {
        Ok(status) => platform::exit_code(status),
        Err(e) => {
            logger.log(&format!("wait failed: {e}"));
            1
        }
    };
    logger.log(&format!("exit pid={pid} code={code}"));
    let _ = out.flush();
    let _ = std::io::stderr().flush();
    code
}
