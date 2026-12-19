#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const STREAM_ARGS: &[&str] = &["--output-format", "stream-json", "--input-format", "stream-json"];
pub const INIT: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"init-1\",\"request\":{\"subtype\":\"initialize\"}}\n";
pub const INIT_REPLY: &[u8] = b"{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"init-1\"}}\n";

pub const SESSION: &str = "11111111-2222-3333-4444-555555555555";
pub const RESUME_ARGS: &[&str] =
    &["--output-format", "stream-json", "--input-format", "stream-json", "--resume=11111111-2222-3333-4444-555555555555"];
pub const FRESH_ARGS: &[&str] =
    &["--output-format", "stream-json", "--input-format", "stream-json", "--session-id=11111111-2222-3333-4444-555555555555"];

pub fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"))
}

/// A private copy of the wrapper, so `disabled` and `logs/` are per test.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
    pub wrapper: PathBuf,
    pub cwd: PathBuf,
}

impl Sandbox {
    pub fn new() -> Sandbox {
        // Same filesystem as the built binary, so the hard link below works.
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let name = if cfg!(windows) { "t3-thread-keeper.exe" } else { "t3-thread-keeper" };
        let wrapper = dir.path().join("bin").join(name);
        fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        // A hard link, not a copy: copying holds a write handle that a child
        // forked by a parallel test can inherit, and exec then fails on Linux
        // with "Text file busy".
        let src = env!("CARGO_BIN_EXE_t3-thread-keeper");
        if fs::hard_link(src, &wrapper).is_err() {
            fs::copy(src, &wrapper).unwrap();
        }
        let cwd = dir.path().join("my proj");
        fs::create_dir_all(&cwd).unwrap();
        Sandbox { dir, wrapper, cwd }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn log_text(&self) -> String {
        fs::read_to_string(self.wrapper.parent().unwrap().join("logs").join("t3-thread-keeper.log")).unwrap_or_default()
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.wrapper.parent().unwrap().to_path_buf()
    }

    /// key=value pairs of one session's keep state file.
    pub fn state(&self, session: &str) -> Option<std::collections::HashMap<String, String>> {
        let text = fs::read_to_string(self.bin_dir().join("keep").join(format!("{session}.state"))).ok()?;
        Some(text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    pub fn state_field(&self, session: &str, key: &str) -> Option<String> {
        self.state(session)?.get(key).cloned()
    }

    /// Waits until the state's `key` equals `want`.
    pub fn wait_state(&self, session: &str, key: &str, want: &str, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if self.state_field(session, key).as_deref() == Some(want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Ends every keeper and claude this sandbox started (tests must not leak them).
    pub fn kill_keepers(&self) {
        let dir = self.bin_dir().join("keep");
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "state") {
                let text = fs::read_to_string(e.path()).unwrap_or_default();
                let pids: Vec<u32> = text
                    .lines()
                    .filter_map(|l| l.split_once('='))
                    .filter(|(k, _)| *k == "keeper_pid" || *k == "claude_pid")
                    .filter_map(|(_, v)| v.parse().ok())
                    .filter(|&p| p > 0)
                    .collect();
                left_running_after(&pids, Duration::from_millis(0));
            }
        }
    }

    /// Like `command`, but on Unix the wrapper gets its own process group so
    /// `t3_kill` can kill the group the way T3 does.
    pub fn command_t3(&self, args: &[&str], envs: &[(&str, &str)]) -> Command {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut c = self.command(args, envs);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        c
    }

    /// The wrapper with the fake claude behind it and a clean environment.
    pub fn command(&self, args: &[&str], envs: &[(&str, &str)]) -> Command {
        let mut c = Command::new(&self.wrapper);
        c.args(args)
            .current_dir(&self.cwd)
            .env("T3RC_REAL_CLAUDE", fake())
            .env_remove("ENABLE_CLAUDEAI_MCP_SERVERS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            c.env(k, v);
        }
        c
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.kill_keepers();
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Kills the wrapper the way T3 does: the whole process tree on Windows
/// (`taskkill /T /F`), the wrapper's process group on Unix.
pub fn t3_kill(child: &Child) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/PID", &child.id().to_string(), "/T", "/F"]).output();
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
}

/// A running wrapper whose output is read line by line.
pub struct Live {
    pub child: Child,
    pub stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<Vec<u8>>,
    pub got: Vec<u8>,
    pub stderr: JoinHandle<Vec<u8>>,
}

impl Live {
    pub fn start(mut cmd: Command) -> Live {
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let stderr = reader(child.stderr.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(out);
            loop {
                let mut line = Vec::new();
                match std::io::BufRead::read_until(&mut r, b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Live { child, stdin, lines: rx, got: Vec::new(), stderr }
    }

    pub fn send(&mut self, bytes: &[u8]) {
        let s = self.stdin.as_mut().unwrap();
        s.write_all(bytes).unwrap();
        s.flush().unwrap();
    }

    /// Reads output until a line containing `needle` arrives.
    pub fn expect(&mut self, needle: &str, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let hit = String::from_utf8_lossy(&line).contains(needle);
                    self.got.extend_from_slice(&line);
                    if hit {
                        return true;
                    }
                }
                Err(_) => return false,
            }
        }
        false
    }

    /// Reads output until `n` bytes in total have arrived.
    pub fn read_bytes(&mut self, n: usize, timeout: Duration) -> Vec<u8> {
        let end = Instant::now() + timeout;
        while self.got.len() < n {
            let Some(left) = end.checked_duration_since(Instant::now()) else { break };
            match self.lines.recv_timeout(left) {
                Ok(line) => self.got.extend_from_slice(&line),
                Err(_) => break,
            }
        }
        self.got.clone()
    }

    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    pub fn wait(&mut self, timeout: Duration) -> Option<i32> {
        wait_timeout(&mut self.child, timeout)
    }
}

pub fn read_pids(path: &Path) -> Vec<u32> {
    assert!(wait_for(path, Duration::from_secs(10)), "fake claude did not start");
    fs::read_to_string(path).unwrap().lines().map(|l| l.parse().unwrap()).collect()
}

pub enum Hold {
    /// Close stdin right after writing.
    Close,
    /// Keep stdin open until this file exists (max 10 s), then close it.
    UntilFile(PathBuf),
    /// Never close stdin; the wrapper must exit on its own.
    Open,
}

pub struct Run {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: Option<i32>,
    pub elapsed: Duration,
}

fn reader<R: Read + Send + 'static>(mut r: R) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = r.read_to_end(&mut v);
        v
    })
}

pub fn wait_for(path: &Path, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
    let pid = pid as i32;
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'),
        Err(_) => !Path::new("/proc").exists(),
    }
}

#[cfg(windows)]
pub fn alive(pid: u32) -> bool {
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

/// Waits until none of `pids` runs; returns (and force-ends) any left.
pub fn left_running_after(pids: &[u32], limit: Duration) -> Vec<u32> {
    let end = Instant::now() + limit;
    while pids.iter().any(|&p| alive(p)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| alive(p)).collect();
    for &p in &left {
        #[cfg(unix)]
        unsafe {
            libc::kill(p as i32, libc::SIGKILL);
        }
        #[cfg(windows)]
        let _ = Command::new("taskkill").args(["/F", "/PID", &p.to_string()]).output();
    }
    left
}

/// Waits for the child with a timeout; kills it and returns None on timeout.
pub fn wait_timeout(child: &mut Child, timeout: Duration) -> Option<i32> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status.code().unwrap_or(-1));
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn run(mut cmd: Command, stdin: &[u8], hold: Hold) -> Run {
    let start = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let out = reader(child.stdout.take().unwrap());
    let err = reader(child.stderr.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let data = stdin.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(&data);
        let _ = input.flush();
        match hold {
            Hold::Close => {}
            Hold::UntilFile(p) => {
                wait_for(&p, Duration::from_secs(10));
            }
            Hold::Open => std::thread::sleep(Duration::from_secs(30)),
        }
        drop(input);
    });
    let code = wait_timeout(&mut child, Duration::from_secs(20));
    let elapsed = start.elapsed();
    let stdout = out.join().unwrap();
    let stderr = err.join().unwrap();
    drop(writer); // may still be sleeping in Hold::Open; it is detached
    Run { stdout, stderr, code, elapsed }
}
