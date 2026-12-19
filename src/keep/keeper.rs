//! The keeper: owns one session's claude, does the Remote Control injection,
//! and outlives the wrapper. While a wrapper is attached it relays bytes; when
//! the wrapper goes away the session is "kept": claude's stdin stays open and
//! its output is drained, so it can keep working through Remote Control.
//!
//! Gotchas:
//! - The lock file is held for the whole life of the process; the OS releases
//!   it however we exit, which is how wrappers tell that we are alive.
//! - Every exit goes through `finish`, which records the final state first.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::state::{now_ms, KeepDir, LaunchSpec, Phase, State, STATE_VERSION};
use super::wire::{self, Op};
use crate::log::Logger;
use crate::platform;
use crate::relay::{self, Injector, LineInfo, TurnEvent};

pub fn ms_env(name: &str, default_ms: u64) -> Duration {
    Duration::from_millis(std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default_ms))
}

pub struct Keeper {
    pub spec: LaunchSpec,
    pub kd: KeepDir,
    pub log: Logger,
    pub inj: Injector,
    pub child: Mutex<Child>,
    pub child_in: Mutex<Option<ChildStdin>>,
    /// The attached wrapper. Shared, never `try_clone`d: see client.rs.
    pub client: Mutex<Option<Arc<TcpStream>>>,
    /// Output claude wrote before the wrapper attached (startup warnings).
    /// `None` once attached.
    pub pending: Mutex<Option<Vec<(u8, Vec<u8>)>>>,
    pub state: Mutex<State>,
    pub busy: AtomicBool,
    /// claude reports background work (agents, shells) still running after
    /// its turn ended. A handback waits for it, but only `T3RC_TASK_WAIT_MS`.
    pub background: AtomicBool,
    /// When a handback first found background work open. Kept across
    /// handbacks that were given up, so T3 retrying cannot restart the bound.
    pub background_wait_since: Mutex<Option<Instant>>,
    pub completed_turn: AtomicBool,
    /// Set while a handback or stop owns the shutdown: claude ending must
    /// then not exit the process before the requester gets its answer.
    pub ending: AtomicBool,
    /// Only one handback or stop at a time.
    pub handing: Mutex<()>,
    /// Request id of our "remote control off" request, and whether its reply came.
    pub off_id: Mutex<Option<String>>,
    pub off_done: AtomicBool,
    /// Requests claude sent to T3 that T3 has not answered yet (id -> subtype).
    /// Whoever removes an entry answers it, so each is answered exactly once.
    pub open_requests: Mutex<HashMap<String, String>>,
}

impl Keeper {
    pub fn logf(&self, msg: &str) {
        self.log.log(&format!("keeper pid={} session={}: {msg}", std::process::id(), self.spec.session.id));
    }

    pub fn update(&self, f: impl FnOnce(&mut State)) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut st);
        if let Err(e) = self.kd.write_state(&st) {
            self.logf(&format!("could not write state: {e}"));
        }
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).phase
    }

    pub fn write_claude(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut slot = self.child_in.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_mut() {
            Some(w) => w.write_all(bytes).and_then(|_| w.flush()),
            None => Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "claude stdin is closed")),
        }
    }

    fn send_frame(&self, kind: u8, payload: &[u8]) -> bool {
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_mut() {
            Some(c) => {
                if wire::write_frame(&mut &**c, kind, payload).is_err() {
                    *slot = None;
                    false
                } else {
                    true
                }
            }
            None => {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                match pending.as_mut() {
                    Some(buf) => {
                        buf.push((kind, payload.to_vec()));
                        true
                    }
                    None => false,
                }
            }
        }
    }

    fn attached(&self) -> bool {
        self.client.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Ends claude: close its stdin, give it the grace period, then kill it
    /// and everything it started.
    pub fn end_claude(&self) {
        *self.child_in.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let grace = ms_env("T3RC_END_GRACE_MS", 10_000);
        let end = Instant::now() + grace;
        loop {
            let done = self.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait().ok().flatten().is_some();
            if done || Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        platform::end_claude(&mut self.child.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Records the final phase and exits the process (releasing the lock).
    pub fn finish(&self, code: i32, remove_state: bool) -> ! {
        if remove_state {
            self.kd.remove_state(&self.spec.session.id);
        } else {
            self.update(|s| {
                s.phase = Phase::Ended;
                s.busy = false;
            });
        }
        self.logf(&format!("exit code={code}"));
        std::process::exit(code);
    }

    fn on_turn(&self, info: &LineInfo) {
        if let Some(open) = info.background_open() {
            if !open {
                *self.background_wait_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            if self.background.swap(open, Ordering::SeqCst) != open && !self.attached() {
                self.logf(if open { "background work started (kept)" } else { "background work ended (kept)" });
            }
        }
        match info.turn_event() {
            TurnEvent::Start => {
                if !self.busy.swap(true, Ordering::SeqCst) {
                    self.update(|s| s.busy = true);
                    if !self.attached() {
                        self.logf("turn start (kept)");
                    }
                }
            }
            TurnEvent::End => {
                self.completed_turn.store(true, Ordering::SeqCst);
                if self.busy.swap(false, Ordering::SeqCst) {
                    self.update(|s| s.busy = false);
                    if !self.attached() {
                        self.logf("turn end (kept)");
                    }
                }
            }
            TurnEvent::None => {}
        }
    }

    fn on_claude_line(&self, line: &[u8]) {
        let info = relay::line_info(line);
        if let Some(off) = self.off_id.lock().unwrap_or_else(|e| e.into_inner()).as_deref() {
            if info.response_id().as_deref() == Some(off) {
                self.logf(&format!("remote_control off response: {}", relay::truncate(String::from_utf8_lossy(line).trim_end(), 400)));
                self.off_done.store(true, Ordering::SeqCst);
                return;
            }
        }
        let action = self.inj.on_claude_line(line);
        if !action.forward {
            let text = String::from_utf8_lossy(line);
            self.logf(&format!("remote_control response: {}", relay::truncate(text.trim_end(), 400)));
            if let Some(reply) = self.inj.our_reply_seen() {
                if !reply.ok {
                    self.logf("Remote Control was not turned on; the session runs without it");
                }
                if reply.cse.is_some() || reply.url.is_some() {
                    self.update(|s| {
                        if reply.cse.is_some() {
                            s.cse = reply.cse.clone();
                        }
                        if reply.url.is_some() {
                            s.url = reply.url.clone();
                        }
                    });
                }
            }
            return;
        }
        self.on_turn(&info);
        let request = info.host_request();
        if let Some((id, subtype)) = &request {
            self.open_requests.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), subtype.clone());
        }
        if let Some(id) = info.cancel_id() {
            self.open_requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }
        if !self.send_frame(wire::FRAME_STDOUT, line) {
            if let Some((id, _)) = &request {
                self.answer_open(id, "while kept");
            }
        }
        if let Some(rc) = action.then_send {
            match self.write_claude(&rc) {
                Ok(()) => self.logf(&format!("sent remote_control request, name={}", self.spec.name)),
                Err(e) => self.logf(&format!("could not send remote_control: {e}")),
            }
        }
    }

    /// Answers request `id` on T3's behalf, unless someone already did.
    /// claude must never wait on a host that is not there.
    fn answer_open(&self, id: &str, when: &str) {
        let Some(subtype) = self.open_requests.lock().unwrap_or_else(|e| e.into_inner()).remove(id) else { return };
        self.logf(&format!("answered {subtype} request {when}"));
        if let Err(e) = self.write_claude(&relay::detached_reply(id, &subtype)) {
            self.logf(&format!("could not answer {subtype}: {e}"));
        }
    }

    /// T3 answered one of claude's requests (or is about to: the line is
    /// written to claude right after this).
    fn note_t3_line(&self, line: &[u8]) {
        self.inj.note_t3_line(line);
        if relay::contains(line, b"control_response") {
            if let Some(id) = relay::line_info(line).response_id() {
                self.open_requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            }
        }
    }

    /// The wrapper is gone (killed, T3 closed stdin, or T3 stopped reading).
    fn detach(&self) {
        let had = self.client.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(c) = had {
            let _ = c.shutdown(Shutdown::Both);
        }
        let open: Vec<String> = self.open_requests.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
        for id in open {
            self.answer_open(&id, "left open by T3");
        }
        if self.phase() != Phase::Attached {
            return;
        }
        if !self.spec.session.resume && !self.completed_turn.load(Ordering::SeqCst) {
            // T3 gave up on a brand-new session before it ever finished a turn
            // (for example a startup timeout); it will retry under a new id.
            self.logf("fresh session abandoned before its first turn, ending claude");
            self.end_claude();
            self.finish(0, true);
        }
        self.update(|s| s.phase = Phase::Kept);
        self.logf("wrapper gone, session kept");
    }

    fn attach(self: &Arc<Self>, stream: TcpStream) {
        let stream = Arc::new(stream);
        {
            let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() || self.phase() != Phase::Starting {
                drop(slot);
                let _ = (&*stream).write_all(&wire::no_line("attached"));
                return;
            }
            let mut w = &*stream;
            if w.write_all(wire::OK).and_then(|_| w.flush()).is_err() {
                return;
            }
            let early = self.pending.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            for (kind, data) in early {
                if wire::write_frame(&mut w, kind, &data).is_err() {
                    return;
                }
            }
            *slot = Some(Arc::clone(&stream));
        }
        self.update(|s| s.phase = Phase::Attached);
        self.logf("wrapper attached");
        relay::for_each_line(&*stream, |line| {
            self.note_t3_line(line);
            self.write_claude(line).is_ok()
        });
        self.detach();
    }

    /// Ends the session when its T3 thread is deleted or archived.
    fn watch_t3(self: &Arc<Self>) {
        let Some(db) = super::t3db::default_db_path() else {
            self.logf("no home folder; not watching T3's database");
            return;
        };
        let every = ms_env("T3RC_DB_POLL_MS", 60_000);
        let mut seen: Option<String> = None;
        let mut last_unknown = String::new();
        loop {
            std::thread::sleep(every);
            match super::t3db::thread_status(&db, &self.spec.session.id, seen.as_deref()) {
                super::t3db::ThreadStatus::Live(t) => seen = Some(t),
                super::t3db::ThreadStatus::Closed => {
                    let Ok(_one) = self.handing.try_lock() else { continue };
                    self.logf("thread closed in T3, ending session");
                    self.update(|s| s.phase = Phase::HandingBack);
                    self.end_session(true, None);
                }
                super::t3db::ThreadStatus::Unknown(why) => {
                    if why != last_unknown {
                        self.logf(&format!("T3 thread status unknown ({why}); keeping the session"));
                        last_unknown = why;
                    }
                }
            }
        }
    }

    fn handle_conn(self: &Arc<Self>, stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let line = {
            let mut s = &stream;
            match wire::read_line_unbuffered(&mut s, 512) {
                Ok(l) => l,
                Err(_) => return,
            }
        };
        let _ = stream.set_read_timeout(None);
        let Some((op, token)) = wire::parse_hello(&line) else { return };
        if token != self.state.lock().unwrap_or_else(|e| e.into_inner()).token {
            return;
        }
        match op {
            Op::Attach => self.attach(stream),
            Op::Handback => self.hand_back(stream, false, false),
            Op::Stop { now, close } => self.hand_back(stream, now, close),
        }
    }

    /// True when the requester hung up (checked without blocking for long).
    fn requester_gone(stream: &TcpStream) -> bool {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut b = [0u8; 1];
        match (&*stream).read(&mut b) {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
        }
    }

    /// Ends the session for a reopening wrapper (handback) or a stop request.
    /// Waits for a running turn (and, for a while, background work) unless
    /// `now`; cancels if the requester leaves
    /// while waiting. `close` also closes the claude.ai session and forgets it.
    fn hand_back(self: &Arc<Self>, stream: TcpStream, now: bool, close: bool) {
        let Ok(_one) = self.handing.try_lock() else {
            let _ = (&stream).write_all(&wire::no_line("busy"));
            return;
        };
        let before = self.phase();
        if before == Phase::Ended {
            let _ = (&stream).write_all(&wire::no_line("ended"));
            return;
        }
        self.update(|s| s.phase = Phase::HandingBack);
        self.logf(if close { "stop requested" } else { "handback requested" });
        let task_wait = ms_env("T3RC_TASK_WAIT_MS", 300_000);
        let mut said_gave_up = false;
        loop {
            let turn = self.busy.load(Ordering::SeqCst);
            let background = self.background.load(Ordering::SeqCst) && {
                let mut since = self.background_wait_since.lock().unwrap_or_else(|e| e.into_inner());
                since.get_or_insert_with(Instant::now).elapsed() < task_wait
            };
            if self.background.load(Ordering::SeqCst) && !background && !said_gave_up {
                self.logf("background work still running after the wait; ending it");
                said_gave_up = true;
            }
            if now || !(turn || background) {
                break;
            }
            if (&stream).write_all(wire::WAIT).is_err() || Self::requester_gone(&stream) {
                let back = if before == Phase::Attached && !self.attached() { Phase::Kept } else { before };
                self.update(|s| s.phase = back);
                self.logf("handback cancelled: requester left while a turn was running");
                return;
            }
        }
        self.end_session(close, Some(&stream));
    }

    /// Ends claude and this keeper. `close` also turns Remote Control off (the
    /// claude.ai session goes away) and forgets the session's state.
    fn end_session(&self, close: bool, reply_to: Option<&TcpStream>) -> ! {
        self.ending.store(true, Ordering::SeqCst);
        // Keep the requester waiting only while we are alive, and never let
        // ending hang (for example on a wrapper that stopped reading): past
        // the deadline the process exits, which ends claude with it.
        // `true` once `done` is written; heartbeat and `done` share the lock so
        // their lines never interleave.
        let replied = Arc::new(Mutex::new(false));
        if let Some(stream) = reply_to.and_then(|s| s.try_clone().ok()) {
            let replied = Arc::clone(&replied);
            std::thread::spawn(move || loop {
                std::thread::sleep(wire::WAIT_EVERY);
                let done = replied.lock().unwrap_or_else(|e| e.into_inner());
                if *done || (&stream).write_all(wire::WAIT).is_err() {
                    return;
                }
            });
        }
        let deadline = ms_env("T3RC_END_GRACE_MS", 10_000) + Duration::from_secs(20);
        std::thread::spawn(move || {
            std::thread::sleep(deadline);
            std::process::exit(0);
        });
        if close {
            let id = relay::new_request_id();
            *self.off_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
            if self.write_claude(&relay::remote_control_off_line(&id)).is_ok() {
                let end = Instant::now() + Duration::from_secs(5);
                while !self.off_done.load(Ordering::SeqCst) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        // A wrapper still attached loses its connection and exits with 1.
        if let Some(c) = self.client.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.shutdown(Shutdown::Both);
        }
        self.end_claude();
        let exited = || self.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait().ok().flatten().is_some();
        let end = Instant::now() + Duration::from_secs(5);
        while !exited() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !exited() {
            // The next claude for this session starts as soon as we answer:
            // this one must be gone first.
            self.logf("claude did not stop in time, killing it");
            platform::kill_claude_now(&mut self.child.lock().unwrap_or_else(|e| e.into_inner()));
            let end = Instant::now() + Duration::from_secs(5);
            while !exited() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if close {
            self.kd.remove_state(&self.spec.session.id);
        } else {
            self.update(|s| {
                s.phase = Phase::Ended;
                s.busy = false;
            });
        }
        self.logf(if close { "stopped" } else { "handed back" });
        if let Some(stream) = reply_to {
            let mut done = replied.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            let _ = (&*stream).write_all(wire::DONE).and_then(|_| (&*stream).flush());
        }
        std::process::exit(0);
    }
}

pub fn keeper_main() -> i32 {
    platform::close_inherited_fds();
    let mut raw = Vec::new();
    if std::io::stdin().read_to_end(&mut raw).is_err() {
        return 2;
    }
    let Some(spec) = LaunchSpec::decode(&raw) else { return 2 };
    let log = Logger::new(&spec.exe_dir);
    let kd = KeepDir::new(&spec.exe_dir);
    let pid = std::process::id();
    // Test hook: a keeper slow to come up.
    std::thread::sleep(ms_env("T3RC_KEEPER_START_DELAY_MS", 0));
    let lock = match kd.open_lock(&kd.lock_path(&spec.session.id)) {
        Ok(f) => f,
        Err(e) => {
            log.log(&format!("keeper pid={pid}: cannot open lock: {e}"));
            return 3;
        }
    };
    if lock.try_lock().is_err() {
        log.log(&format!("keeper pid={pid}: another keeper holds session {}", spec.session.id));
        return 3;
    }
    // Before claude starts, so claude and its watchdog inherit the new scope.
    platform::leave_host_scope(&spec.session.id, &|m| log.log(&format!("keeper pid={pid}: {m}")));
    if now_ms() > spec.deadline_ms {
        // The wrapper gave up on us and may be running claude itself.
        log.log(&format!("keeper pid={pid}: came up after the wrapper stopped waiting; not starting claude"));
        return 5;
    }
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            log.log(&format!("keeper pid={pid}: cannot listen: {e}"));
            return 4;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let mut st = State {
        version: STATE_VERSION,
        keeper_pid: pid,
        claude_pid: 0,
        port,
        token: wire::token(),
        launch_id: spec.launch_id.clone(),
        session: spec.session.id.clone(),
        cwd: spec.cwd.to_string_lossy().into_owned(),
        name: spec.name.clone(),
        cse: spec.reattach.clone(),
        url: None,
        phase: Phase::Starting,
        busy: false,
        started: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    // Written before claude starts, so a wrapper that stops waiting right now
    // still finds this keeper's pid to end it.
    let _ = kd.write_state(&st);
    let mut child = match platform::spawn_claude_with(&spec.real, &spec.args, &spec.cwd) {
        Ok(c) => c,
        Err(e) => {
            log.log(&format!("keeper pid={pid}: cannot start {}: {e}", spec.real.display()));
            st.phase = Phase::Ended;
            let _ = kd.write_state(&st);
            return 4;
        }
    };
    platform::after_spawn(&child, &log);
    st.claude_pid = child.id();
    let child_in = child.stdin.take();
    let child_out = child.stdout.take().expect("piped stdout");
    let child_err = child.stderr.take().expect("piped stderr");
    let inj = Injector::new(Some(spec.name.clone()), true, spec.reattach.clone());
    let k = Arc::new(Keeper {
        spec,
        kd,
        log,
        inj,
        child: Mutex::new(child),
        child_in: Mutex::new(child_in),
        client: Mutex::new(None),
        pending: Mutex::new(Some(Vec::new())),
        state: Mutex::new(st.clone()),
        busy: AtomicBool::new(false),
        background: AtomicBool::new(false),
        background_wait_since: Mutex::new(None),
        completed_turn: AtomicBool::new(false),
        ending: AtomicBool::new(false),
        handing: Mutex::new(()),
        off_id: Mutex::new(None),
        off_done: AtomicBool::new(false),
        open_requests: Mutex::new(HashMap::new()),
    });
    k.update(|_| {});
    k.logf(&format!("started claude pid={} port={port} resume={}", st.claude_pid, k.spec.session.resume));

    let ke = Arc::clone(&k);
    std::thread::spawn(move || {
        let mut r = child_err;
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if !ke.send_frame(wire::FRAME_STDERR, &buf[..n]) {
                        let text = String::from_utf8_lossy(&buf[..n]);
                        ke.logf(&format!("claude stderr: {}", relay::truncate(text.trim_end(), 400)));
                    }
                }
            }
        }
    });

    let ko = Arc::clone(&k);
    std::thread::spawn(move || {
        relay::for_each_line(child_out, |line| {
            ko.on_claude_line(line);
            true
        });
        // claude closed its output: it is ending on its own.
        let status = loop {
            if let Some(s) = ko.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait().ok().flatten() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let code = platform::exit_code(status);
        if ko.ending.load(Ordering::SeqCst) {
            return; // a handback or stop is ending us and will exit
        }
        ko.send_frame(wire::FRAME_EXIT, &code.to_be_bytes());
        if ko.attached() {
            if let Some(c) = ko.client.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = c.shutdown(Shutdown::Write);
            }
        }
        ko.logf(&format!("claude exited code={code}"));
        ko.finish(code, false);
    });

    let kw = Arc::clone(&k);
    std::thread::spawn(move || kw.watch_t3());

    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let kc = Arc::clone(&k);
        std::thread::spawn(move || kc.handle_conn(conn));
    }
    drop(lock);
    0
}
