//! The short-lived middle process. It starts the keeper and exits at once, so
//! the keeper has no live parent in the wrapper's process tree: T3's
//! `taskkill /T` walks parent links and cannot reach it.
//!
//! On Unix there are two of them. T3 there lists the wrapper's descendants
//! about once a second and later kills every process it ever saw in the list.
//! So the first one starts only a second one, and that one waits until the
//! first is gone, which puts it outside the tree, before it starts the keeper.

use std::io::{Read, Write};

use crate::platform;

pub fn launcher_main() -> i32 {
    platform::close_inherited_fds();
    let code = pass_on_spec(platform::spawn_from_launcher);
    // Test hook: a launcher that is slow to go away.
    std::thread::sleep(super::keeper::ms_env("T3RC_LAUNCHER_LINGER_MS", 0));
    code
}

/// The second launcher (Unix only).
pub fn detached_launcher_main() -> i32 {
    platform::wait_until_orphaned(std::time::Duration::from_secs(5));
    pass_on_spec(platform::spawn_keeper)
}

/// Starts the next process and hands it the launch spec from our stdin. It is
/// not waited for: our exit is what detaches it.
fn pass_on_spec(start: fn(&std::path::Path) -> std::io::Result<std::process::Child>) -> i32 {
    let mut spec = Vec::new();
    if std::io::stdin().read_to_end(&mut spec).is_err() {
        return 2;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return 2,
    };
    let mut next = match start(&exe) {
        Ok(k) => k,
        Err(_) => return 3,
    };
    if let Some(mut stdin) = next.stdin.take() {
        let _ = stdin.write_all(&spec);
    }
    0
}
