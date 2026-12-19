//! OS-specific process handling. Each OS module provides:
//! `args_for_log() -> String`, `spawn_claude(&Path) -> io::Result<Child>`
//! (stdin/stdout piped, stderr inherited), `after_spawn(&Child, &Logger)` and
//! `end_claude(&mut Child)` and `watchdog_main() -> i32`.

use std::process::ExitStatus;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

pub fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    status.code().unwrap_or(1)
}
