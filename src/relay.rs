//! The byte relay between T3 and claude, and the one line we add.
//!
//! Gotchas:
//! - Nothing here parses JSON. Lines are matched with byte substrings so every
//!   byte passes through exactly as it came.
//! - Only the reply to our exact request id is hidden from T3. Matching just the
//!   "t3rc-" prefix would also swallow any message that quotes such an id.
//! - The initialize id is recorded before the line is written to claude, so it
//!   is always known by the time claude answers it.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

pub const OUR_ID_PREFIX: &str = "t3rc-";

/// Calls `f` with each line including its trailing '\n' (the last one may lack
/// it). Stops at EOF, on a read error, or when `f` returns false.
pub fn for_each_line<R: Read>(r: R, mut f: impl FnMut(&[u8]) -> bool) {
    let mut reader = BufReader::with_capacity(64 * 1024, r);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {
                if !f(&line) {
                    return;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                if !line.is_empty() {
                    f(&line);
                }
                return;
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    find(hay, needle).is_some()
}

pub fn init_request_id(line: &[u8]) -> Option<String> {
    if !contains(line, b"\"subtype\":\"initialize\"") {
        return None;
    }
    let key = b"\"request_id\"";
    let mut i = find(line, key)? + key.len();
    let skip_ws = |mut i: usize| {
        while i < line.len() && line[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    i = skip_ws(i);
    if line.get(i) != Some(&b':') {
        return None;
    }
    i = skip_ws(i + 1);
    if line.get(i) != Some(&b'"') {
        return None;
    }
    let start = i + 1;
    let len = line[start..].iter().position(|&b| b == b'"')?;
    String::from_utf8(line[start..start + len].to_vec()).ok()
}

pub fn new_request_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        // Never fail over an id: fall back to time and pid.
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = DefaultHasher::new();
            (now.as_nanos(), std::process::id(), i).hash(&mut h);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{OUR_ID_PREFIX}{hex}")
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The v0.1.0 line (no keep options); the direct path builds it through
/// `remote_control_line_with`.
#[cfg(test)]
pub fn remote_control_line(request_id: &str, name: &str) -> Vec<u8> {
    remote_control_line_with(request_id, name, &RcOptions { keep: false, reattach: None })
}

/// Extra fields of the remote_control request used in keep mode. Both are
/// internal Claude Code options (keep the claude.ai session listed after the
/// process exits; rejoin an earlier session instead of creating one).
pub struct RcOptions<'a> {
    pub keep: bool,
    pub reattach: Option<&'a str>,
}

pub fn remote_control_line_with(request_id: &str, name: &str, opts: &RcOptions) -> Vec<u8> {
    let mut extra = String::new();
    if opts.keep {
        extra.push_str(",\"keep_session_on_exit\":true");
    }
    if let Some(cse) = opts.reattach {
        extra.push_str(&format!(",\"reattach_session_id\":\"{}\"", json_escape(cse)));
    }
    format!(
        "{{\"type\":\"control_request\",\"request_id\":\"{}\",\"request\":{{\"subtype\":\"remote_control\",\"enabled\":true,\"name\":\"{}\"{extra}}}}}\n",
        json_escape(request_id),
        json_escape(name)
    )
    .into_bytes()
}

/// Turns Remote Control off, which also closes the claude.ai session.
pub fn remote_control_off_line(request_id: &str) -> Vec<u8> {
    format!(
        "{{\"type\":\"control_request\",\"request_id\":\"{}\",\"request\":{{\"subtype\":\"remote_control\",\"enabled\":false}}}}\n",
        json_escape(request_id)
    )
    .into_bytes()
}

/// The first `"key":"value"` in the line (whitespace allowed around ':').
/// The value is returned as written, without unescaping.
pub fn json_str_field(line: &[u8], key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let needle = needle.as_bytes();
    let mut from = 0;
    while let Some(pos) = find(&line[from..], needle) {
        let mut i = from + pos + needle.len();
        while i < line.len() && line[i].is_ascii_whitespace() {
            i += 1;
        }
        if line.get(i) == Some(&b':') {
            i += 1;
            while i < line.len() && line[i].is_ascii_whitespace() {
                i += 1;
            }
            if line.get(i) == Some(&b'"') {
                let start = i + 1;
                let len = line[start..].iter().position(|&b| b == b'"')?;
                return String::from_utf8(line[start..start + len].to_vec()).ok();
            }
        }
        from = from + pos + 1;
    }
    None
}

/// A request claude sends to its host (T3), as (request_id, subtype).
#[cfg(test)]
pub fn host_request(line: &[u8]) -> Option<(String, String)> {
    line_info(line).host_request()
}

/// What the keeper answers when claude asks its host something while T3 is
/// away. Permission requests are denied: never grant more than T3 would.
pub fn detached_reply(request_id: &str, subtype: &str) -> Vec<u8> {
    let id = json_escape(request_id);
    if subtype == "can_use_tool" {
        format!("{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"{id}\",\"response\":{{\"behavior\":\"deny\",\"message\":\"T3 is not attached\"}}}}}}\n")
    } else {
        format!("{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"error\",\"request_id\":\"{id}\",\"error\":\"T3 is not attached\"}}}}\n")
    }
    .into_bytes()
}

pub enum TurnEvent {
    Start,
    End,
    None,
}

/// Whether a claude output line starts or ends a turn.
#[cfg(test)]
pub fn turn_event(line: &[u8]) -> TurnEvent {
    line_info(line).turn_event()
}

/// The top-level fields of one stream-json line that keep mode looks at.
///
/// Gotcha: parsed for real, never matched by prefix. Real claude does not put
/// "type" first (its result line starts with "duration_api_ms"), and nested
/// objects carry their own "type" keys before the top-level one.
#[derive(Default, serde::Deserialize)]
pub struct LineInfo {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub subtype: Option<String>,
    pub request_id: Option<String>,
    request: Option<serde_json::Value>,
    response: Option<serde_json::Value>,
    tasks: Option<serde_json::Value>,
}

/// Anything that is not a JSON object gives an empty `LineInfo`.
pub fn line_info(line: &[u8]) -> LineInfo {
    serde_json::from_slice(line).unwrap_or_default()
}

fn str_in(v: &Option<serde_json::Value>, key: &str) -> Option<String> {
    v.as_ref()?.get(key)?.as_str().map(str::to_string)
}

impl LineInfo {
    fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    pub fn turn_event(&self) -> TurnEvent {
        match self.kind.as_deref() {
            Some("result") => TurnEvent::End,
            Some("assistant" | "user" | "stream_event") => TurnEvent::Start,
            _ => TurnEvent::None,
        }
    }

    /// (request_id, subtype) of a control_request.
    pub fn host_request(&self) -> Option<(String, String)> {
        if !self.is("control_request") {
            return None;
        }
        Some((self.request_id.clone()?, str_in(&self.request, "subtype").unwrap_or_default()))
    }

    /// The request a control_response answers.
    pub fn response_id(&self) -> Option<String> {
        if !self.is("control_response") {
            return None;
        }
        str_in(&self.response, "request_id")
    }

    /// The request a control_cancel_request withdraws.
    pub fn cancel_id(&self) -> Option<String> {
        if !self.is("control_cancel_request") {
            return None;
        }
        self.request_id.clone()
    }

    /// From a background_tasks_changed line: whether background work is open.
    pub fn background_open(&self) -> Option<bool> {
        if !self.is("system") || self.subtype.as_deref() != Some("background_tasks_changed") {
            return None;
        }
        Some(self.tasks.as_ref()?.as_array().is_some_and(|t| !t.is_empty()))
    }
}

pub fn session_name(prefix: &str, cwd: &Path) -> String {
    let folder = cwd
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned());
    format!("{prefix} · {folder}")
}

pub fn machine_prefix_from(os: &str, proc_version: Option<&str>) -> &'static str {
    match os {
        "windows" => "T3",
        "macos" => "T3 Mac",
        _ if proc_version.is_some_and(|v| v.to_ascii_lowercase().contains("microsoft")) => "T3 WSL",
        _ => "T3 Linux",
    }
}

pub fn machine_prefix() -> &'static str {
    let version = if cfg!(target_os = "linux") { std::fs::read_to_string("/proc/version").ok() } else { None };
    machine_prefix_from(std::env::consts::OS, version.as_deref())
}

/// Cuts `s` to `max_chars` characters, adding "..." when it cut.
pub fn truncate(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// What became of our remote_control request.
#[derive(Debug, Clone)]
pub struct RcReply {
    pub ok: bool,
    pub cse: Option<String>,
    pub url: Option<String>,
}

/// What to do with one claude output line.
pub struct ClaudeLine {
    /// False only for the reply to our own request.
    pub forward: bool,
    /// Write this to claude after forwarding the line.
    pub then_send: Option<Vec<u8>>,
}

/// The injection logic, shared by the direct wrapper and the keeper. Safe to
/// use from the T3-input thread and the claude-output thread at once.
pub struct Injector {
    name: Option<String>,
    keep: bool,
    reattach: Option<String>,
    pub init_id: OnceLock<String>,
    pub our_id: OnceLock<String>,
    injected: AtomicBool,
    reply: Mutex<Option<RcReply>>,
}

impl Injector {
    pub fn new(name: Option<String>, opts_keep: bool, reattach: Option<String>) -> Injector {
        Injector {
            name,
            keep: opts_keep,
            reattach,
            init_id: OnceLock::new(),
            our_id: OnceLock::new(),
            injected: AtomicBool::new(false),
            reply: Mutex::new(None),
        }
    }

    pub fn note_t3_line(&self, line: &[u8]) {
        if self.init_id.get().is_none() {
            if let Some(id) = init_request_id(line) {
                let _ = self.init_id.set(id);
            }
        }
    }

    pub fn on_claude_line(&self, line: &[u8]) -> ClaudeLine {
        self.on_claude_line_named(line, self.name.as_deref())
    }

    fn on_claude_line_named(&self, line: &[u8], name: Option<&str>) -> ClaudeLine {
        if let Some(our) = self.our_id.get() {
            if contains(line, format!("\"request_id\":\"{our}\"").as_bytes()) {
                let reply = RcReply {
                    ok: contains(line, b"\"subtype\":\"success\""),
                    cse: json_str_field(line, "bridge_session_id"),
                    url: json_str_field(line, "session_url"),
                };
                *self.reply.lock().unwrap_or_else(|e| e.into_inner()) = Some(reply);
                return ClaudeLine { forward: false, then_send: None };
            }
        }
        let mut then_send = None;
        if let (Some(name), Some(init)) = (name, self.init_id.get()) {
            if !self.injected.load(Ordering::SeqCst)
                && contains(line, b"\"control_response\"")
                && contains(line, format!("\"{init}\"").as_bytes())
            {
                self.injected.store(true, Ordering::SeqCst);
                let id = new_request_id();
                let _ = self.our_id.set(id.clone());
                let opts = RcOptions { keep: self.keep, reattach: self.reattach.as_deref() };
                then_send = Some(remote_control_line_with(&id, name, &opts));
            }
        }
        ClaudeLine { forward: true, then_send }
    }

    pub fn our_reply_seen(&self) -> Option<RcReply> {
        self.reply.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// State both pumps share. `child_in` is `None` once claude's stdin is closed.
/// Derefs to the injector, so `shared.init_id` and `shared.our_id` work.
pub struct Shared<W> {
    pub child_in: Mutex<Option<W>>,
    pub inj: Injector,
}

impl<W> Shared<W> {
    pub fn new(child_in: W) -> Self {
        Shared { child_in: Mutex::new(Some(child_in)), inj: Injector::new(None, false, None) }
    }
}

impl<W> std::ops::Deref for Shared<W> {
    type Target = Injector;
    fn deref(&self) -> &Injector {
        &self.inj
    }
}

fn write_child<W: Write>(shared: &Shared<W>, bytes: &[u8]) -> std::io::Result<()> {
    let mut slot = shared.child_in.lock().unwrap_or_else(|e| e.into_inner());
    match slot.as_mut() {
        Some(w) => w.write_all(bytes).and_then(|_| w.flush()),
        None => Err(std::io::Error::new(ErrorKind::BrokenPipe, "claude stdin is closed")),
    }
}

/// T3 -> claude. Closes claude's stdin when T3's input ends.
pub fn pump_stdin<R: Read, W: Write>(from: R, shared: &Shared<W>) {
    for_each_line(from, |line| {
        shared.note_t3_line(line);
        write_child(shared, line).is_ok()
    });
    let mut slot = shared.child_in.lock().unwrap_or_else(|e| e.into_inner());
    *slot = None;
}

/// claude -> T3. `inject` is the session name when this run should turn on
/// Remote Control. Returns when claude's output ends (false) or when T3 stops
/// reading our output (true).
pub fn pump_stdout<R: Read, O: Write, W: Write>(
    from: R,
    to: &mut O,
    shared: &Shared<W>,
    inject: Option<&str>,
    log: &dyn Fn(&str),
) -> bool {
    let mut t3_gone = false;
    for_each_line(from, |line| {
        let action = shared.inj.on_claude_line_named(line, inject);
        if !action.forward {
            // T3 never sent this request, so it must not see the reply.
            let text = String::from_utf8_lossy(line);
            log(&format!("remote_control response: {}", truncate(text.trim_end(), 400)));
            return true;
        }
        if to.write_all(line).and_then(|_| to.flush()).is_err() {
            t3_gone = true;
            return false;
        }
        if let Some(rc) = action.then_send {
            match write_child(shared, &rc) {
                Ok(()) => log(&format!("sent remote_control request, name={}", inject.unwrap_or_default())),
                Err(e) => log(&format!("could not send remote_control: {e}")),
            }
        }
        true
    });
    t3_gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::Path;

    fn lines_of(input: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for_each_line(Cursor::new(input.to_vec()), |l| {
            out.push(l.to_vec());
            true
        });
        out
    }

    const INIT: &[u8] = b"{\"type\":\"control_request\",\"request_id\" : \"abc\",\"request\":{\"subtype\":\"initialize\"}}\n";
    const INIT_REPLY: &[u8] = b"{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"abc\"}}\n";

    #[test]
    fn splits_lines_keeping_endings() {
        assert_eq!(lines_of(b"a\nb\r\nc"), vec![b"a\n".to_vec(), b"b\r\n".to_vec(), b"c".to_vec()]);
    }

    #[test]
    fn finds_initialize_request_id() {
        assert_eq!(init_request_id(INIT), Some("abc".to_string()));
        assert_eq!(init_request_id(b"{\"request_id\":\"abc\",\"request\":{\"subtype\":\"other\"}}\n"), None);
    }

    #[test]
    fn new_request_id_shape() {
        let id = new_request_id();
        assert!(id.starts_with("t3rc-"));
        let hex = &id[5..];
        assert_eq!(hex.len(), 32);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(id, new_request_id());
    }

    #[test]
    fn remote_control_line_exact() {
        let got = remote_control_line("t3rc-0", "T3 · a\"b\\c\u{1}");
        let want = "{\"type\":\"control_request\",\"request_id\":\"t3rc-0\",\"request\":{\"subtype\":\"remote_control\",\"enabled\":true,\"name\":\"T3 · a\\\"b\\\\c\\u0001\"}}\n";
        assert_eq!(String::from_utf8(got).unwrap(), want);
    }

    #[test]
    fn session_name_uses_last_folder() {
        assert_eq!(session_name("T3 WSL", Path::new("/home/u/proj/")), "T3 WSL · proj");
        #[cfg(windows)]
        assert_eq!(session_name("T3", Path::new("C:\\a\\한글 폴더")), "T3 · 한글 폴더");
    }

    #[test]
    fn truncate_cuts_on_chars() {
        assert_eq!(truncate("가나다", 2), "가나...");
        assert_eq!(truncate("가나", 2), "가나");
    }

    #[test]
    fn prefix_per_machine() {
        assert_eq!(machine_prefix_from("linux", Some("Linux version 6.6 microsoft-standard-WSL2")), "T3 WSL");
        assert_eq!(machine_prefix_from("linux", Some("Linux version 6.6 (Microsoft@x)")), "T3 WSL");
        assert_eq!(machine_prefix_from("linux", Some("Linux version 6.6")), "T3 Linux");
        assert_eq!(machine_prefix_from("linux", None), "T3 Linux");
        assert_eq!(machine_prefix_from("macos", None), "T3 Mac");
        assert_eq!(machine_prefix_from("windows", None), "T3");
    }

    fn shared() -> Shared<Vec<u8>> {
        Shared::new(Vec::new())
    }

    fn child_in(s: &Shared<Vec<u8>>) -> Vec<u8> {
        s.child_in.lock().unwrap().clone().unwrap_or_default()
    }

    #[test]
    fn stdin_pump_relays_and_records_init() {
        // Keep a copy: the pump drops the writer at EOF, like closing the pipe.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        struct Tee(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Tee {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let st = Shared::new(Tee(seen.clone()));
        let mut input = INIT.to_vec();
        input.extend_from_slice(b"hello\n");
        pump_stdin(Cursor::new(input.clone()), &st);
        assert_eq!(*seen.lock().unwrap(), input);
        assert_eq!(st.init_id.get().map(String::as_str), Some("abc"));
        assert!(st.child_in.lock().unwrap().is_none(), "writer closed at EOF");
    }

    fn run_stdout(s: &Shared<Vec<u8>>, source: &[u8], inject: Option<&str>) -> Vec<u8> {
        let mut to = Vec::new();
        pump_stdout(Cursor::new(source.to_vec()), &mut to, s, inject, &|_| {});
        to
    }

    #[test]
    fn injects_once_after_init_response() {
        let s = shared();
        s.init_id.set("abc".into()).unwrap();
        let mut src = INIT_REPLY.to_vec();
        src.extend_from_slice(INIT_REPLY);
        let to = run_stdout(&s, &src, Some("T3 · x"));
        assert_eq!(to, src, "both replies reach T3");
        let sent = child_in(&s);
        let our = s.our_id.get().expect("our id set").clone();
        assert_eq!(sent, remote_control_line(&our, "T3 · x"));
    }

    #[test]
    fn our_response_is_hidden() {
        let s = shared();
        s.init_id.set("abc".into()).unwrap();
        s.our_id.set("t3rc-1111".into()).unwrap();
        let ours = b"{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"t3rc-1111\"}}\n";
        let mut src = b"one\n".to_vec();
        src.extend_from_slice(ours);
        src.extend_from_slice(b"two\n");
        assert_eq!(run_stdout(&s, &src, None), b"one\ntwo\n".to_vec());
    }

    #[test]
    fn escaped_mention_of_prefix_is_not_swallowed() {
        let s = shared();
        s.our_id.set("t3rc-1111".into()).unwrap();
        let line = b"{\"type\":\"user\",\"text\":\"log: \\\"request_id\\\":\\\"t3rc-deadbeef\\\"\"}\n";
        assert_eq!(run_stdout(&s, line, None), line.to_vec());
    }

    #[test]
    fn rc_line_with_keep_exact() {
        let got = remote_control_line_with("t3rc-0", "T3 · x", &RcOptions { keep: true, reattach: None });
        let want = "{\"type\":\"control_request\",\"request_id\":\"t3rc-0\",\"request\":{\"subtype\":\"remote_control\",\"enabled\":true,\"name\":\"T3 · x\",\"keep_session_on_exit\":true}}\n";
        assert_eq!(String::from_utf8(got).unwrap(), want);
    }

    #[test]
    fn rc_line_with_reattach_exact() {
        let got = remote_control_line_with("t3rc-0", "T3 · x", &RcOptions { keep: true, reattach: Some("cse_01A") });
        let want = "{\"type\":\"control_request\",\"request_id\":\"t3rc-0\",\"request\":{\"subtype\":\"remote_control\",\"enabled\":true,\"name\":\"T3 · x\",\"keep_session_on_exit\":true,\"reattach_session_id\":\"cse_01A\"}}\n";
        assert_eq!(String::from_utf8(got).unwrap(), want);
    }

    #[test]
    fn rc_line_without_options_equals_v010() {
        let opts = RcOptions { keep: false, reattach: None };
        assert_eq!(remote_control_line_with("t3rc-0", "T3 · x", &opts), remote_control_line("t3rc-0", "T3 · x"));
    }

    #[test]
    fn rc_off_line_exact() {
        let want = "{\"type\":\"control_request\",\"request_id\":\"t3rc-9\",\"request\":{\"subtype\":\"remote_control\",\"enabled\":false}}\n";
        assert_eq!(String::from_utf8(remote_control_off_line("t3rc-9")).unwrap(), want);
    }

    const RC_REPLY: &[u8] = b"{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"t3rc-1\",\"response\":{\"session_url\":\"https://claude.ai/code/session_01A\",\"bridge_session_id\":\"cse_01A\",\"keeps_session_on_exit\":true}}}\n";

    #[test]
    fn json_field_reads_cse_and_url() {
        assert_eq!(json_str_field(RC_REPLY, "bridge_session_id").as_deref(), Some("cse_01A"));
        assert_eq!(json_str_field(RC_REPLY, "session_url").as_deref(), Some("https://claude.ai/code/session_01A"));
        assert_eq!(json_str_field(b"{\"a\" : \"b\"}", "a").as_deref(), Some("b"));
        assert_eq!(json_str_field(RC_REPLY, "missing"), None);
    }

    #[test]
    fn host_request_only_at_line_start() {
        let req = b"{\"type\":\"control_request\",\"request_id\":\"h1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\"}}\n";
        assert_eq!(host_request(req), Some(("h1".to_string(), "can_use_tool".to_string())));
        let quoted = b"{\"type\":\"user\",\"text\":\"{\\\"type\\\":\\\"control_request\\\"\"}\n";
        assert_eq!(host_request(quoted), None);
        let unquoted_inside = b"{\"type\":\"user\",\"x\":{\"type\":\"control_request\",\"request_id\":\"h2\"}}\n";
        assert_eq!(host_request(unquoted_inside), None);
    }

    #[test]
    fn detached_reply_exact() {
        let deny = "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"h1\",\"response\":{\"behavior\":\"deny\",\"message\":\"T3 is not attached\"}}}\n";
        assert_eq!(String::from_utf8(detached_reply("h1", "can_use_tool")).unwrap(), deny);
        let err = "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"h2\",\"error\":\"T3 is not attached\"}}\n";
        assert_eq!(String::from_utf8(detached_reply("h2", "hook_callback")).unwrap(), err);
    }

    #[test]
    fn turn_events() {
        assert!(matches!(turn_event(b"{\"type\":\"assistant\",\"m\":1}\n"), TurnEvent::Start));
        assert!(matches!(turn_event(b"{\"type\":\"user\",\"m\":1}\n"), TurnEvent::Start));
        assert!(matches!(turn_event(b"{\"type\":\"stream_event\"}\n"), TurnEvent::Start));
        assert!(matches!(turn_event(b"{\"type\":\"result\",\"subtype\":\"success\"}\n"), TurnEvent::End));
        assert!(matches!(turn_event(b"{\"type\":\"system\",\"subtype\":\"init\"}\n"), TurnEvent::None));
        assert!(matches!(turn_event(b"{\"type\":\"system\",\"x\":\"{\\\"type\\\":\\\"result\\\"\"}\n"), TurnEvent::None));
    }

    /// Shaped like real claude 2.1.351 output: "type" is not the first key,
    /// and nested objects carry their own "type" before the top-level one.
    const REAL_RESULT: &[u8] = b"{\"duration_api_ms\":1766,\"stop_reason\":\"end_turn\",\"usage\":{\"iterations\":[{\"input_tokens\":2,\"type\":\"message\"}]},\"subtype\":\"success\",\"result\":\"OK\",\"ttft_ms\":1279,\"type\":\"result\",\"duration_ms\":1374}\n";

    #[test]
    fn turn_event_reads_the_top_level_type() {
        assert!(matches!(turn_event(REAL_RESULT), TurnEvent::End));
        let assistant_late = b"{\"message\":{\"type\":\"message\",\"role\":\"assistant\"},\"type\":\"assistant\"}\n";
        assert!(matches!(turn_event(assistant_late), TurnEvent::Start));
        let nested_only = b"{\"type\":\"system\",\"x\":{\"type\":\"result\"}}\n";
        assert!(matches!(turn_event(nested_only), TurnEvent::None));
        assert!(matches!(turn_event(b"not json\n"), TurnEvent::None));
    }

    #[test]
    fn host_request_reads_the_top_level_type() {
        let late = b"{\"request_id\":\"h3\",\"request\":{\"input\":{\"subtype\":\"x\",\"type\":\"y\"},\"subtype\":\"can_use_tool\"},\"type\":\"control_request\"}\n";
        assert_eq!(host_request(late), Some(("h3".to_string(), "can_use_tool".to_string())));
    }

    #[test]
    fn injector_records_reply() {
        let inj = Injector::new(Some("T3 · x".into()), true, Some("cse_old".into()));
        inj.note_t3_line(INIT);
        let first = inj.on_claude_line(INIT_REPLY);
        assert!(first.forward);
        let sent = String::from_utf8(first.then_send.expect("rc line after init reply")).unwrap();
        assert!(sent.contains("\"keep_session_on_exit\":true,\"reattach_session_id\":\"cse_old\""), "{sent}");
        let our = json_str_field(sent.as_bytes(), "request_id").unwrap();
        assert!(inj.our_reply_seen().is_none());
        let reply = String::from_utf8_lossy(RC_REPLY).replace("t3rc-1", &our);
        let r = inj.on_claude_line(reply.as_bytes());
        assert!(!r.forward, "our reply is hidden");
        assert!(r.then_send.is_none());
        let seen = inj.our_reply_seen().expect("reply recorded");
        assert!(seen.ok);
        assert_eq!(seen.cse.as_deref(), Some("cse_01A"));
        assert_eq!(seen.url.as_deref(), Some("https://claude.ai/code/session_01A"));
        assert!(inj.on_claude_line(INIT_REPLY).then_send.is_none(), "inject only once");
    }

    #[test]
    fn no_inject_when_none() {
        let s = shared();
        s.init_id.set("abc".into()).unwrap();
        run_stdout(&s, INIT_REPLY, None);
        assert!(child_in(&s).is_empty());
        assert!(s.our_id.get().is_none());
    }
}
