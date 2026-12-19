//! Commands for people: `--t3rc-list` and `--t3rc-stop <S|all> [--now]`.

use std::path::Path;

use super::client::hand_back;
use super::state::KeepDir;
use super::wire::Op;
use crate::log::Logger;
use crate::platform;

pub fn list_main(exe_dir: &Path) -> i32 {
    let kd = KeepDir::new(exe_dir);
    for st in kd.list_states().into_iter().filter(|s| kd.keeper_alive(&s.session)) {
        let mem = platform::memory_mb(st.claude_pid).map(|m| format!("{m}MB")).unwrap_or_else(|| "-".into());
        println!(
            "{}  {}  busy={}  {}  {}  claude={}  mem={}",
            st.session,
            st.phase.as_str(),
            st.busy,
            st.name,
            st.url.as_deref().unwrap_or("-"),
            st.claude_pid,
            mem
        );
    }
    0
}

pub fn stop_main(exe_dir: &Path, args: &[String]) -> i32 {
    let Some(target) = args.first() else {
        eprintln!("usage: t3-thread-keeper --t3rc-stop <session id|all> [--now]");
        return 2;
    };
    let now = args.iter().any(|a| a == "--now");
    let kd = KeepDir::new(exe_dir);
    let log = Logger::new(exe_dir);
    let targets: Vec<String> = if target == "all" {
        kd.list_states().into_iter().map(|s| s.session).filter(|s| kd.keeper_alive(s)).collect()
    } else {
        vec![target.clone()]
    };
    for s in targets {
        if !kd.keeper_alive(&s) {
            println!("not running {s}");
            continue;
        }
        log.log(&format!("stop requested by command for session {s}"));
        if hand_back(&kd, &s, Op::Stop { now, close: true }, &log) {
            kd.remove_state(&s);
            println!("stopped {s}");
        } else {
            println!("could not stop {s}");
        }
    }
    0
}
