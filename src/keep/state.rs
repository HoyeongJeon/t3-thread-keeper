//! Files under `<exe_dir>/keep/`: a lock the keeper holds for its whole life,
//! a lock wrappers hold while they hand back or launch, and a small state file.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::decide::SessionArg;

pub const STATE_VERSION: u32 = 1;

pub struct KeepDir {
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Attached,
    Kept,
    HandingBack,
    Ended,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Attached => "attached",
            Phase::Kept => "kept",
            Phase::HandingBack => "handing-back",
            Phase::Ended => "ended",
        }
    }

    fn parse(s: &str) -> Option<Phase> {
        [Phase::Starting, Phase::Attached, Phase::Kept, Phase::HandingBack, Phase::Ended]
            .into_iter()
            .find(|p| p.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub version: u32,
    pub keeper_pid: u32,
    pub claude_pid: u32,
    pub port: u16,
    pub token: String,
    pub launch_id: String,
    pub session: String,
    pub cwd: String,
    pub name: String,
    pub cse: Option<String>,
    pub url: Option<String>,
    pub phase: Phase,
    pub busy: bool,
    pub started: String,
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '\n' | '\r' | '=' => out.push_str(&format!("%{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl State {
    fn encode(&self) -> String {
        let opt = |o: &Option<String>| o.clone().unwrap_or_default();
        let pairs: [(&str, String); 14] = [
            ("version", self.version.to_string()),
            ("keeper_pid", self.keeper_pid.to_string()),
            ("claude_pid", self.claude_pid.to_string()),
            ("port", self.port.to_string()),
            ("token", self.token.clone()),
            ("launch_id", self.launch_id.clone()),
            ("session", self.session.clone()),
            ("cwd", self.cwd.clone()),
            ("name", self.name.clone()),
            ("cse", opt(&self.cse)),
            ("url", opt(&self.url)),
            ("phase", self.phase.as_str().to_string()),
            ("busy", self.busy.to_string()),
            ("started", self.started.clone()),
        ];
        pairs.iter().map(|(k, v)| format!("{k}={}\n", pct_encode(v))).collect()
    }

    fn decode(text: &str) -> Option<State> {
        let mut m = std::collections::HashMap::new();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                m.insert(k.to_string(), pct_decode(v));
            }
        }
        let get = |k: &str| m.get(k).cloned().unwrap_or_default();
        let opt = |k: &str| m.get(k).filter(|v| !v.is_empty()).cloned();
        Some(State {
            version: m.get("version")?.parse().ok()?,
            keeper_pid: get("keeper_pid").parse().unwrap_or(0),
            claude_pid: get("claude_pid").parse().unwrap_or(0),
            port: get("port").parse().unwrap_or(0),
            token: get("token"),
            launch_id: get("launch_id"),
            session: get("session"),
            cwd: get("cwd"),
            name: get("name"),
            cse: opt("cse"),
            url: opt("url"),
            phase: Phase::parse(&get("phase")).unwrap_or(Phase::Ended),
            busy: get("busy") == "true",
            started: get("started"),
        })
    }
}

impl KeepDir {
    pub fn new(exe_dir: &Path) -> KeepDir {
        KeepDir { dir: exe_dir.join("keep") }
    }

    pub fn lock_path(&self, s: &str) -> PathBuf {
        self.dir.join(format!("{s}.lock"))
    }

    pub fn launch_lock_path(&self, s: &str) -> PathBuf {
        self.dir.join(format!("{s}.launch.lock"))
    }

    pub fn state_path(&self, s: &str) -> PathBuf {
        self.dir.join(format!("{s}.state"))
    }

    /// Opens (creating) a lock file. Locks are released by the OS however the
    /// holder exits, so a held lock always means a live holder.
    pub fn open_lock(&self, path: &Path) -> io::Result<File> {
        fs::create_dir_all(&self.dir)?;
        OpenOptions::new().create(true).truncate(false).write(true).open(path)
    }

    pub fn keeper_alive(&self, s: &str) -> bool {
        let path = self.lock_path(s);
        if !path.exists() {
            return false;
        }
        match OpenOptions::new().write(true).open(&path) {
            Ok(f) => match f.try_lock() {
                Ok(()) => false, // dropped right away, which unlocks
                Err(fs::TryLockError::WouldBlock) => true,
                Err(_) => false,
            },
            Err(_) => false,
        }
    }

    pub fn read_state(&self, s: &str) -> Option<State> {
        State::decode(&fs::read_to_string(self.state_path(s)).ok()?)
    }

    pub fn write_state(&self, st: &State) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.state_path(&st.session);
        let tmp = path.with_extension(format!("state.{}.tmp", std::process::id()));
        {
            let mut opts = OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            use std::io::Write;
            opts.open(&tmp)?.write_all(st.encode().as_bytes())?;
        }
        fs::rename(&tmp, &path)
    }

    pub fn remove_state(&self, s: &str) {
        let _ = fs::remove_file(self.state_path(s));
    }

    pub fn list_states(&self) -> Vec<State> {
        let mut out: Vec<State> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "state"))
            .filter_map(|e| State::decode(&fs::read_to_string(e.path()).ok()?))
            .collect();
        out.sort_by(|a, b| a.session.cmp(&b.session));
        out
    }
}

/// claude's arguments as T3 gave them: the raw command-line tail on Windows
/// (re-quoting would change it), the argument list on Unix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeArgs {
    Raw(String),
    List(Vec<OsString>),
}

/// Everything a keeper needs, sent by the wrapper over the launcher's stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub launch_id: String,
    pub session: SessionArg,
    pub real: PathBuf,
    pub cwd: PathBuf,
    pub args: ClaudeArgs,
    pub name: String,
    pub reattach: Option<String>,
    pub exe_dir: PathBuf,
    /// Unix time in ms after which the wrapper has stopped waiting: a keeper
    /// that gets this far later must not start claude.
    pub deadline_ms: u64,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        s.to_string_lossy().into_owned().into_bytes()
    }
}

fn os_from(b: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(b)
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(&b).into_owned())
    }
}

impl LaunchSpec {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        let mut put = |k: &str, v: &[u8]| out.push_str(&format!("{k}={}\n", hex(v)));
        put("launch_id", self.launch_id.as_bytes());
        put("session", self.session.id.as_bytes());
        put("resume", if self.session.resume { b"1" } else { b"0" });
        put("real", &os_bytes(self.real.as_os_str()));
        put("cwd", &os_bytes(self.cwd.as_os_str()));
        put("name", self.name.as_bytes());
        if let Some(r) = &self.reattach {
            put("reattach", r.as_bytes());
        }
        put("exe_dir", &os_bytes(self.exe_dir.as_os_str()));
        put("deadline", self.deadline_ms.to_string().as_bytes());
        match &self.args {
            ClaudeArgs::Raw(s) => put("raw", s.as_bytes()),
            ClaudeArgs::List(v) => {
                put("list", b"");
                for a in v {
                    put("arg", &os_bytes(a));
                }
            }
        }
        out.into_bytes()
    }

    pub fn decode(data: &[u8]) -> Option<LaunchSpec> {
        let text = std::str::from_utf8(data).ok()?;
        let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
        for line in text.lines() {
            let (k, v) = line.split_once('=')?;
            fields.push((k.to_string(), unhex(v)?));
        }
        let one = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let s = |k: &str| one(k).and_then(|v| String::from_utf8(v).ok());
        let args = if let Some(raw) = s("raw") {
            ClaudeArgs::Raw(raw)
        } else if one("list").is_some() {
            ClaudeArgs::List(fields.iter().filter(|(n, _)| n == "arg").map(|(_, v)| os_from(v.clone())).collect())
        } else {
            return None;
        };
        Some(LaunchSpec {
            launch_id: s("launch_id")?,
            session: SessionArg { id: s("session")?, resume: one("resume")? == b"1" },
            real: PathBuf::from(os_from(one("real")?)),
            cwd: PathBuf::from(os_from(one("cwd")?)),
            args,
            name: s("name")?,
            reattach: s("reattach"),
            exe_dir: PathBuf::from(os_from(one("exe_dir")?)),
            deadline_ms: s("deadline")?.parse().ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::SessionArg;
    use std::ffi::OsString;

    const S: &str = "11111111-2222-3333-4444-555555555555";

    fn sample() -> State {
        State {
            version: 1,
            keeper_pid: 10,
            claude_pid: 11,
            port: 5000,
            token: "ab".repeat(16),
            launch_id: "l1".into(),
            session: S.into(),
            cwd: "C:\\a\\한글 폴더=%\nx".into(),
            name: "T3 · 한글 폴더".into(),
            cse: Some("cse_01A".into()),
            url: None,
            phase: Phase::Kept,
            busy: true,
            started: "2026-12-17 10:00:00".into(),
        }
    }

    #[test]
    fn state_round_trip() {
        let t = tempfile::tempdir().unwrap();
        let kd = KeepDir::new(t.path());
        kd.write_state(&sample()).unwrap();
        assert_eq!(kd.read_state(S), Some(sample()));
        assert_eq!(kd.list_states(), vec![sample()]);
        kd.remove_state(S);
        assert_eq!(kd.read_state(S), None);
    }

    #[test]
    fn state_missing_version_is_none() {
        let t = tempfile::tempdir().unwrap();
        let kd = KeepDir::new(t.path());
        std::fs::create_dir_all(&kd.dir).unwrap();
        std::fs::write(kd.state_path(S), "session=x\nport=1\n").unwrap();
        assert_eq!(kd.read_state(S), None);
    }

    #[test]
    fn keeper_alive_tracks_lock() {
        let t = tempfile::tempdir().unwrap();
        let kd = KeepDir::new(t.path());
        assert!(!kd.keeper_alive(S));
        std::fs::create_dir_all(&kd.dir).unwrap();
        let f = std::fs::OpenOptions::new().create(true).write(true).open(kd.lock_path(S)).unwrap();
        f.try_lock().unwrap();
        assert!(kd.keeper_alive(S));
        drop(f);
        assert!(!kd.keeper_alive(S));
    }

    #[test]
    fn launch_spec_round_trip() {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut list = vec![OsString::from("--resume"), OsString::from("한글 이름")];
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            list.push(OsString::from_vec(vec![0xff, 0xfe, b'a']));
        }
        for args in [ClaudeArgs::Raw("--settings \"{\\\"a\\\":1}\" \"--add-dir=C:\\경로 공백\"".into()), ClaudeArgs::List(list)] {
            let spec = LaunchSpec {
                launch_id: "abc".into(),
                session: SessionArg { id: S.into(), resume: true },
                real: "C:\\x\\claude.exe".into(),
                cwd: "C:\\한글 폴더".into(),
                args,
                name: "T3 · 한글 폴더".into(),
                reattach: Some("cse_1".into()),
                exe_dir: "C:\\dev\\bin".into(),
                deadline_ms: 1_797_000_000_123,
            };
            assert_eq!(LaunchSpec::decode(&spec.encode()), Some(spec));
        }
        assert_eq!(LaunchSpec::decode(b"garbage"), None);
    }
}
