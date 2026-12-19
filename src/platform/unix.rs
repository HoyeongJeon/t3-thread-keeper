//! Unix: claude runs in its own process group, and a small watchdog process
//! kills that group when the wrapper goes away, however it goes away.
//!
//! Why a watchdog: macOS has nothing like Linux's PDEATHSIG or a Windows job,
//! and claude does not always stop when its stdin closes. T3 runs claude with
//! permission checks off, so a claude left connected to Remote Control could
//! act on remote instructions while invisible in T3.
//!
//! Gotchas:
//! - The watchdog holds the read end of a pipe whose only write end is ours
//!   (close-on-exec, so neither claude nor the watchdog inherits it). When we
//!   die, even by SIGKILL, the kernel closes it and the watchdog sees EOF.
//! - The watchdog has its own process group, so a kill aimed at our group
//!   does not take it down too.
//! - claude in its own group is not in the terminal's foreground group. Fine
//!   under T3 (pipes, no terminal); do not expect a terminal session to work.
//! - PDEATHSIG fires when the spawning *thread* exits, so spawn from main.

use std::io::{self, Read};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::keep::state::ClaudeArgs;
use crate::log::Logger;

pub fn args_for_log() -> String {
    std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
}

pub fn spawn_claude(real: &Path) -> io::Result<Child> {
    let mut cmd = Command::new(real);
    cmd.args(std::env::args_os().skip(1));
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    cmd.spawn()
}

pub fn current_args() -> ClaudeArgs {
    ClaudeArgs::List(std::env::args_os().skip(1).collect())
}

/// claude for a keeper: own process group, all three streams piped. Call from
/// the keeper's main thread (PDEATHSIG follows the spawning thread).
pub fn spawn_claude_with(real: &Path, args: &ClaudeArgs, cwd: &Path) -> io::Result<Child> {
    let mut cmd = Command::new(real);
    match args {
        ClaudeArgs::List(list) => {
            cmd.args(list);
        }
        ClaudeArgs::Raw(tail) => {
            cmd.args(tail.split_whitespace());
        }
    }
    cmd.current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    cmd.spawn()
}

/// Drops every descriptor above stderr that we inherited (for example T3's
/// liveness pipe on WSL), so a long-lived keeper does not hold T3's ends open.
pub fn close_inherited_fds() {
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = if max <= 0 || max > 65536 { 1024 } else { max as i32 };
    for fd in 3..max {
        unsafe { libc::close(fd) };
    }
}

/// Where it has no systemd scope to stop (macOS, some Linux), T3 marks each
/// claude with this variable and, when it lets go, SIGKILLs every process
/// that carries it. A kept session must not inherit it.
const T3_SWEEP_MARK: &str = "T3CODE_CLAUDE_CLI";

pub fn spawn_launcher(exe: &Path) -> io::Result<Child> {
    Command::new(exe)
        .arg("--t3rc-launch")
        .env_remove(T3_SWEEP_MARK)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// What the launcher starts: the second launcher, told whose exit to wait for.
pub fn spawn_from_launcher(exe: &Path) -> io::Result<Child> {
    Command::new(exe)
        .arg("--t3rc-launch-detached")
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Waits until the launcher named in our arguments is no longer our parent.
pub fn wait_until_orphaned(limit: Duration) {
    let launcher = std::env::args().nth(2).and_then(|a| a.parse::<i32>().ok());
    let until = std::time::Instant::now() + limit;
    while Some(unsafe { libc::getppid() }) == launcher && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A new session (setsid) takes the keeper out of the wrapper's process group,
/// so T3's group kill and WSL's `kill -TERM 0` do not reach it.
pub fn spawn_keeper(exe: &Path) -> io::Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.arg("--t3rc-keeper").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// T3 on Linux (WSL) starts each claude inside a transient systemd user
/// scope and stops that scope when it lets go of the thread, which kills
/// every process still in it. setsid does not leave a cgroup, so the keeper
/// asks the user manager to move it into a scope of its own. Without a
/// systemd user manager (macOS, Linux without systemd) there is nothing to
/// leave. On failure the keeper runs on where it is, as before.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn leave_host_scope(session: &str, log: &dyn Fn(&str)) {
    #[cfg(target_os = "linux")]
    {
        let cgroup = || std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        if !cgroup().contains("/user@") {
            return;
        }
        let pid = std::process::id().to_string();
        let unit = format!("t3rc-keeper-{pid}.scope");
        let description = format!("t3-thread-keeper keeper for {session}");
        let out = Command::new("busctl")
            .args(["--user", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1"])
            .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))"])
            .args([unit.as_str(), "fail", "3", "PIDs", "au", "1", pid.as_str()])
            .args(["CollectMode", "s", "inactive-or-failed", "Description", "s", description.as_str(), "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                log(&format!("could not leave T3's systemd scope: {}", String::from_utf8_lossy(&o.stderr).trim()));
                return;
            }
            Err(e) => {
                log(&format!("could not leave T3's systemd scope: busctl: {e}"));
                return;
            }
        }
        // systemd moves us when it runs the job; claude must start after that.
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < until {
            if cgroup().contains(&unit) {
                log(&format!("moved to systemd scope {unit}"));
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        log(&format!("systemd did not move us to {unit} in time"));
    }
}

/// Resident memory from /proc (Linux); `None` elsewhere.
pub fn memory_mb(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = status.lines().find(|l| l.starts_with("VmRSS:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

pub fn kill_pid(pid: u32) {
    if pid > 1 {
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
}

pub fn after_spawn(child: &Child, log: &Logger) {
    let pgid = child.id() as i32;
    if let Err(e) = start_watchdog(pgid) {
        log.log(&format!("watchdog: {e}"));
    }
    if let Err(e) = forward_signals(pgid) {
        log.log(&format!("signal forwarding: {e}"));
    }
}

/// Ends claude's whole group now. The watchdog follows up with SIGKILL after we
/// exit if anything is still there.
pub fn end_claude(child: &mut Child) {
    unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
}

/// For a claude that did not stop when asked: kill it and its group now.
pub fn kill_claude_now(child: &mut Child) {
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
}

fn start_watchdog(pgid: i32) -> io::Result<()> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let (read_end, write_end) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    if unsafe { libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Command::new(std::env::current_exe()?)
        .arg("--t3rc-watchdog")
        .arg(pgid.to_string())
        .stdin(Stdio::from(read_end))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Held until we exit; its closing is the watchdog's signal.
    std::mem::forget(write_end);
    Ok(())
}

fn forward_signals(pgid: i32) -> io::Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    std::thread::spawn(move || {
        for sig in signals.forever() {
            unsafe { libc::kill(-pgid, sig) };
        }
    });
    Ok(())
}

pub fn watchdog_main() -> i32 {
    let Some(pgid) = std::env::args().nth(2).and_then(|a| a.parse::<i32>().ok()).filter(|&p| p > 1) else {
        return 2;
    };
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    let mut buf = [0u8; 256];
    let mut stdin = io::stdin();
    loop {
        match stdin.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let gone = || unsafe { libc::kill(-pgid, 0) } != 0;
    if gone() {
        return 0;
    }
    unsafe { libc::kill(-pgid, libc::SIGTERM) };
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if gone() {
            return 0;
        }
    }
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
    0
}
