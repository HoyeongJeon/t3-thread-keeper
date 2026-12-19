//! The wrapper's side of keep mode: make sure exactly one keeper holds the
//! session, attach to it, and relay T3's stdio over the local connection.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::keeper::ms_env;
use super::state::{ClaudeArgs, KeepDir, LaunchSpec, Phase, State};
use super::wire::{self, Op};
use crate::decide::SessionArg;
use crate::log::Logger;
use crate::platform;

pub struct KeptRun<'a> {
    pub exe: PathBuf,
    pub exe_dir: PathBuf,
    pub real: PathBuf,
    pub cwd: PathBuf,
    pub session: SessionArg,
    pub name: String,
    pub args: ClaudeArgs,
    pub log: &'a Logger,
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Kills a keeper we cannot talk to and waits for its lock to go. With
/// `launch`, only the keeper of that launch is killed (pids in an older state
/// file may belong to other processes by now).
pub fn force_end_keeper(kd: &KeepDir, s: &str, launch: Option<&str>, log: &Logger) -> bool {
    if let Some(st) = kd.read_state(s).filter(|st| launch.is_none_or(|l| st.launch_id == l)) {
        log.log(&format!("killing keeper pid={} of session {s}", st.keeper_pid));
        platform::kill_pid(st.keeper_pid);
        if st.claude_pid > 0 {
            platform::kill_pid(st.claude_pid);
        }
    }
    wait_until(Duration::from_secs(10), || !kd.keeper_alive(s))
}

fn read_line(stream: &TcpStream) -> Option<Vec<u8>> {
    let mut s = stream;
    wire::read_line_unbuffered(&mut s, 512).ok()
}

fn connect(st: &State, op: &Op) -> Option<TcpStream> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], st.port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).ok()?;
    s.write_all(&wire::hello_line(op, &st.token)).ok()?;
    Some(s)
}

/// Asks the live keeper of `s` to end its claude (after any running turn) and
/// waits for it without a time limit while the keeper keeps sending `wait`
/// lines. A keeper that cannot be reached, stays silent, or refuses for
/// `T3RC_RETRY_MS` is killed. Returns true once no keeper holds the session.
pub fn hand_back(kd: &KeepDir, s: &str, op: Op, log: &Logger) -> bool {
    let retry = ms_env("T3RC_RETRY_MS", 30_000);
    let mut failing_since: Option<Instant> = None;
    loop {
        if !kd.keeper_alive(s) {
            return true;
        }
        let answered = kd.read_state(s).and_then(|st| {
            let stream = connect(&st, &op)?;
            let _ = stream.set_read_timeout(Some(retry));
            loop {
                let line = read_line(&stream)?;
                if line != wire::WAIT {
                    return Some(line);
                }
            }
        });
        match answered {
            Some(line) if line == wire::DONE => {
                log.log(&format!("keep: session {s} handed back"));
                return wait_until(Duration::from_secs(10), || !kd.keeper_alive(s));
            }
            // Anything else, including "no busy" (another handback or stop
            // holds it): that one finishes well within the retry window, or
            // the keeper is stuck and gets killed.
            _ => {
                let since = *failing_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= retry {
                    log.log(&format!("keep: keeper of {s} does not answer"));
                    return force_end_keeper(kd, s, None, log);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// With `keep-disabled`: end a keeper still holding this session, so the
/// direct run that follows is the only claude. False if it could not be ended.
pub fn release_for_direct(exe_dir: &std::path::Path, s: &str, log: &Logger) -> bool {
    let kd = KeepDir::new(exe_dir);
    if !kd.keeper_alive(s) {
        return true;
    }
    let lock = match kd.open_lock(&kd.launch_lock_path(s)) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if lock.lock().is_err() {
        return false;
    }
    !kd.keeper_alive(s) || hand_back(&kd, s, Op::Handback, log)
}

enum Launch {
    Attached(TcpStream),
    /// No keeper holds the session: running claude directly is safe.
    Nothing,
    /// A keeper we started still holds the session and could not be ended.
    Stuck,
}

/// Launches a keeper and attaches to it. On any failure the keeper it started
/// is ended, and `Nothing` is returned only once no keeper holds the session,
/// so falling back to a direct run never makes two claudes.
fn launch_and_attach(run: &KeptRun, kd: &KeepDir) -> Launch {
    let wait = ms_env("T3RC_LAUNCH_WAIT_MS", 10_000);
    let s = &run.session.id;
    let launch_id = wire::token();
    let spec = LaunchSpec {
        launch_id: launch_id.clone(),
        session: run.session.clone(),
        real: run.real.clone(),
        cwd: run.cwd.clone(),
        args: run.args.clone(),
        name: run.name.clone(),
        reattach: kd.read_state(s).and_then(|st| st.cse),
        exe_dir: run.exe_dir.clone(),
        deadline_ms: super::state::now_ms() + wait.as_millis() as u64,
    };
    let mut launcher = match platform::spawn_launcher(&run.exe) {
        Ok(l) => l,
        Err(e) => {
            run.log.log(&format!("keep: cannot start launcher: {e}"));
            return Launch::Nothing;
        }
    };
    if let Some(mut stdin) = launcher.stdin.take() {
        let _ = stdin.write_all(&spec.encode());
    }
    let _ = launcher.wait();

    let mut ready = None;
    wait_until(wait, || match kd.read_state(s) {
        Some(st) if st.launch_id == launch_id && (st.port != 0 || st.phase == Phase::Ended) => {
            ready = Some(st);
            true
        }
        _ => false,
    });
    let attached = ready.filter(|st| st.phase == Phase::Starting).and_then(|st| {
        let stream = connect(&st, &Op::Attach)?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let reply = read_line(&stream)?;
        let _ = stream.set_read_timeout(None);
        (reply == wire::OK).then_some(stream)
    });
    if let Some(stream) = attached {
        return Launch::Attached(stream);
    }
    run.log.log("keep: keeper did not come up");
    // Past the deadline a keeper that has not taken the lock yet never starts
    // claude. One that has writes its state (with its pid) before starting
    // claude: give it a moment to show up, then end it.
    wait_until(Duration::from_secs(5), || {
        !kd.keeper_alive(s) || kd.read_state(s).is_some_and(|st| st.launch_id == launch_id)
    });
    if !kd.keeper_alive(s) || force_end_keeper(kd, s, Some(&launch_id), run.log) {
        Launch::Nothing
    } else {
        Launch::Stuck
    }
}

/// Runs this T3 session through a keeper. `None` means keep mode could not be
/// used and nothing is holding the session: run claude directly.
pub fn run_kept(run: &KeptRun) -> Option<i32> {
    let kd = KeepDir::new(&run.exe_dir);
    let s = run.session.id.clone();
    let launch_lock = match kd.open_lock(&kd.launch_lock_path(&s)) {
        Ok(f) => f,
        Err(e) => {
            run.log.log(&format!("keep mode unavailable: {e}"));
            return None;
        }
    };
    if let Err(e) = launch_lock.lock() {
        run.log.log(&format!("keep mode unavailable: lock: {e}"));
        return None;
    }
    if kd.keeper_alive(&s) && !hand_back(&kd, &s, Op::Handback, run.log) {
        // Starting another claude now would put two on one session.
        run.log.log("keep: the old keeper could not be ended; not starting claude");
        eprintln!("t3-thread-keeper: an earlier claude for this session could not be stopped");
        return Some(1);
    }
    let launched = launch_and_attach(run, &kd);
    drop(launch_lock);
    match launched {
        Launch::Attached(stream) => Some(relay_attached(stream)),
        Launch::Nothing => {
            run.log.log("keep mode unavailable: running directly");
            None
        }
        Launch::Stuck => {
            run.log.log("keep: the keeper we started could not be ended; not starting claude");
            eprintln!("t3-thread-keeper: could not start this session safely; try again");
            Some(1)
        }
    }
}

/// T3 stdin -> keeper; keeper frames -> T3 stdout/stderr; returns our exit code.
///
/// One socket shared by both threads (`&TcpStream` reads and writes): on
/// Windows, `shutdown` on a `try_clone` copy sometimes fails with WSAENOTCONN,
/// and then the keeper would never hear that T3 closed stdin.
fn relay_attached(stream: TcpStream) -> i32 {
    let we_closed = Arc::new(AtomicBool::new(false));
    let stream = Arc::new(stream);
    let up_stream = Arc::clone(&stream);
    let wc = Arc::clone(&we_closed);
    std::thread::spawn(move || {
        let mut up = &*up_stream;
        let mut stdin = std::io::stdin();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if up.write_all(&buf[..n]).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        wc.store(true, Ordering::SeqCst);
        if up_stream.shutdown(Shutdown::Write).is_err() {
            // The keeper must learn that T3 closed stdin; leaving closes the
            // connection, which tells it just as well.
            std::process::exit(0);
        }
    });
    let mut down = &*stream;
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        match wire::read_frame(&mut down) {
            Ok(Some((wire::FRAME_STDOUT, data))) => {
                if out.write_all(&data).and_then(|_| out.flush()).is_err() {
                    return 1; // T3 stopped reading
                }
            }
            Ok(Some((wire::FRAME_STDERR, data))) => {
                let _ = err.write_all(&data).and_then(|_| err.flush());
            }
            Ok(Some((wire::FRAME_EXIT, data))) if data.len() == 4 => {
                return i32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return if we_closed.load(Ordering::SeqCst) { 0 } else { 1 },
        }
    }
}
