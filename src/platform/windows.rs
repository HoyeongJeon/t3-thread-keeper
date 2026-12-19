//! Windows: pass T3's command line through as raw text, and put claude in a
//! job object so it dies with the wrapper.
//!
//! Gotchas:
//! - Re-quoting parsed arguments changes the text claude receives (quotes
//!   dropped or added, spaces collapsed), so the raw tail of our own command
//!   line is handed over unchanged instead.
//! - The job handle is never closed. Windows closes it when the wrapper exits,
//!   however it exits, and KILL_ON_JOB_CLOSE then ends claude and everything it
//!   started (MCP servers, tool processes).

use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::keep::state::ClaudeArgs;
use crate::log::Logger;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Our command line without the program name, exactly as received.
pub fn raw_args_tail(cmdline: &str) -> &str {
    let rest = if let Some(after) = cmdline.strip_prefix('"') {
        match after.find('"') {
            Some(i) => &after[i + 1..],
            None => "",
        }
    } else {
        match cmdline.find(' ') {
            Some(i) => &cmdline[i..],
            None => "",
        }
    };
    rest.trim_start_matches(' ')
}

fn own_command_line() -> String {
    unsafe {
        let p = windows_sys::Win32::System::Environment::GetCommandLineW();
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

pub fn args_for_log() -> String {
    raw_args_tail(&own_command_line()).to_string()
}

pub fn spawn_claude(real: &Path) -> io::Result<Child> {
    let cmdline = own_command_line();
    let tail = raw_args_tail(&cmdline);
    let mut cmd = Command::new(real);
    if !tail.is_empty() {
        cmd.raw_arg(tail);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    cmd.spawn()
}

pub fn current_args() -> ClaudeArgs {
    ClaudeArgs::Raw(raw_args_tail(&own_command_line()).to_string())
}

/// claude for a keeper: T3's raw argument tail, no console window, all three
/// streams piped (the keeper forwards stderr too).
pub fn spawn_claude_with(real: &Path, args: &ClaudeArgs, cwd: &Path) -> io::Result<Child> {
    let mut cmd = Command::new(real);
    match args {
        ClaudeArgs::Raw(tail) if !tail.is_empty() => {
            cmd.raw_arg(tail);
        }
        ClaudeArgs::Raw(_) => {}
        ClaudeArgs::List(list) => {
            cmd.args(list);
        }
    }
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
}

/// T3's pipes are inheritable handles in the wrapper. Without this, every
/// process we start would inherit them and keep T3's pipes open after we die.
pub fn make_std_handles_private() {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() && h as isize != -1 {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

pub fn spawn_launcher(exe: &Path) -> io::Result<Child> {
    make_std_handles_private();
    Command::new(exe)
        .arg("--t3rc-launch")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

/// The keeper must outlive T3's `taskkill /T` of the wrapper's tree: it is
/// started by the launcher, which exits at once, so no live parent links it to
/// the wrapper. Breaking away from any job is tried first and skipped if the
/// job does not allow it.
pub fn spawn_keeper(exe: &Path) -> io::Result<Child> {
    make_std_handles_private();
    let spawn = |flags: u32| {
        Command::new(exe)
            .arg("--t3rc-keeper")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base))
}

/// Windows needs no second launcher; see the Unix version.
pub fn spawn_from_launcher(exe: &Path) -> io::Result<Child> {
    spawn_keeper(exe)
}

pub fn wait_until_orphaned(_limit: std::time::Duration) {}

pub fn kill_pid(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

pub fn memory_mb(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = K32GetProcessMemoryInfo(h, &mut c, c.cb);
        CloseHandle(h);
        (ok != 0).then(|| c.WorkingSetSize as u64 / 1_048_576)
    }
}

/// Nothing to do on Windows; see `make_std_handles_private`.
/// Only Linux T3 puts claude in a systemd scope; see the Unix version.
pub fn leave_host_scope(_session: &str, _log: &dyn Fn(&str)) {}

pub fn close_inherited_fds() {}

pub fn after_spawn(child: &Child, log: &Logger) {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            log.log(&format!("job object: create failed: {}", io::Error::last_os_error()));
            return;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            log.log(&format!("job object: set limit failed: {}", io::Error::last_os_error()));
            return;
        }
        if AssignProcessToJobObject(job, child.as_raw_handle() as _) == 0 {
            log.log(&format!("job object: assign failed: {}", io::Error::last_os_error()));
        }
        // `job` is deliberately leaked; see the note at the top.
    }
}

/// Ends claude now. Our exit then closes the job, which ends anything claude
/// started.
pub fn end_claude(child: &mut Child) {
    let _ = child.kill();
}

pub fn kill_claude_now(child: &mut Child) {
    let _ = child.kill();
}

pub fn watchdog_main() -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_quoted_program_name() {
        assert_eq!(raw_args_tail("\"C:\\a b\\x.exe\"  --p 1"), "--p 1");
    }

    #[test]
    fn strips_bare_program_name() {
        assert_eq!(raw_args_tail("x.exe --p"), "--p");
        assert_eq!(raw_args_tail("x.exe"), "");
    }

    #[test]
    fn keeps_inner_spacing_and_quotes() {
        assert_eq!(raw_args_tail("x.exe a  \"b\""), "a  \"b\"");
    }
}
