//! The short-lived middle process. It starts the keeper and exits at once, so
//! the keeper has no live parent in the wrapper's process tree: T3's
//! `taskkill /T` walks parent links and cannot reach it.

use std::io::{Read, Write};

use crate::platform;

pub fn launcher_main() -> i32 {
    platform::close_inherited_fds();
    let mut spec = Vec::new();
    if std::io::stdin().read_to_end(&mut spec).is_err() {
        return 2;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return 2,
    };
    let mut keeper = match platform::spawn_keeper(&exe) {
        Ok(k) => k,
        Err(_) => return 3,
    };
    if let Some(mut stdin) = keeper.stdin.take() {
        let _ = stdin.write_all(&spec);
    }
    // Not waited for: our exit is what detaches it.
    0
}
