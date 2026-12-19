//! Finding the real claude binary.
//!
//! The install differs per machine: Windows has ~/.local/bin/claude.exe, WSL
//! has an npm install under ~/.nvm (only on PATH in interactive shells), and
//! the Mac is unknown. So nothing is hard-coded except the last fallback.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub struct LocateCtx {
    pub env_override: Option<OsString>,
    pub exe_dir: PathBuf,
    pub path_var: Option<OsString>,
    pub home: Option<PathBuf>,
    pub self_exe: PathBuf,
}

pub fn claude_file_name() -> &'static str {
    if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    }
}

pub fn find_real_claude(ctx: &LocateCtx) -> Result<PathBuf, String> {
    if let Some(p) = ctx.env_override.as_ref().filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }

    if let Ok(text) = fs::read_to_string(ctx.exe_dir.join("real-claude.txt")) {
        if let Some(line) = text.lines().next().map(str::trim).filter(|l| !l.is_empty()) {
            return Ok(PathBuf::from(line));
        }
    }

    // Comparing canonical paths stops an endless loop if the wrapper itself is
    // ever installed under the name "claude".
    let me = fs::canonicalize(&ctx.self_exe).ok();
    if let Some(path_var) = &ctx.path_var {
        for dir in std::env::split_paths(path_var) {
            // An empty or relative entry means the current folder, which is
            // T3's project folder: never run a "claude" found there.
            if !dir.is_absolute() {
                continue;
            }
            let p = dir.join(claude_file_name());
            if !is_executable(&p) {
                continue;
            }
            if me.is_some() && fs::canonicalize(&p).ok() == me {
                continue;
            }
            return Ok(p);
        }
    }

    #[cfg(unix)]
    if let Some(home) = &ctx.home {
        if let Some(p) = newest_nvm_claude(&home.join(".nvm").join("versions").join("node")) {
            return Ok(p);
        }
    }

    if let Some(home) = &ctx.home {
        let p = home.join(".local").join("bin").join(claude_file_name());
        if is_executable(&p) {
            return Ok(p);
        }
    }

    Err(format!(
        "no {} found (checked T3RC_REAL_CLAUDE, real-claude.txt, PATH{}, ~/.local/bin)",
        claude_file_name(),
        if cfg!(unix) { ", ~/.nvm/versions/node/*/bin" } else { "" }
    ))
}

#[cfg(unix)]
fn newest_nvm_claude(versions: &Path) -> Option<PathBuf> {
    let mut names: Vec<OsString> = fs::read_dir(versions).ok()?.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    names.sort();
    names.reverse();
    names
        .into_iter()
        .map(|n| versions.join(n).join("bin").join("claude"))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = fs::metadata(p) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_exe(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn ctx(root: &Path) -> LocateCtx {
        LocateCtx {
            env_override: None,
            exe_dir: root.join("wrapper"),
            path_var: Some(OsString::new()),
            home: Some(root.join("home")),
            self_exe: root.join("wrapper").join("t3-thread-keeper"),
        }
    }

    #[test]
    fn env_override_wins_even_if_missing() {
        let t = tempfile::tempdir().unwrap();
        let mut c = ctx(t.path());
        c.env_override = Some(OsString::from("/nope/claude"));
        assert_eq!(find_real_claude(&c).unwrap(), PathBuf::from("/nope/claude"));
    }

    #[test]
    fn real_claude_txt_first_line_trimmed() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        fs::create_dir_all(&c.exe_dir).unwrap();
        fs::write(c.exe_dir.join("real-claude.txt"), "  /x/claude \nignored\n").unwrap();
        assert_eq!(find_real_claude(&c).unwrap(), PathBuf::from("/x/claude"));
    }

    #[test]
    fn path_search_skips_self() {
        let t = tempfile::tempdir().unwrap();
        let mut c = ctx(t.path());
        let a = t.path().join("a");
        let b = t.path().join("b");
        make_exe(&a.join(claude_file_name()));
        make_exe(&b.join(claude_file_name()));
        c.self_exe = a.join(claude_file_name());
        c.path_var = Some(std::env::join_paths([&a, &b]).unwrap());
        assert_eq!(find_real_claude(&c).unwrap(), b.join(claude_file_name()));
    }

    #[test]
    fn empty_and_relative_path_entries_are_ignored() {
        let t = tempfile::tempdir().unwrap();
        let mut c = ctx(t.path());
        // "" and "." both mean the current folder, which is T3's project folder.
        let cwd_claude = std::env::current_dir().unwrap().join(claude_file_name());
        let had_one = cwd_claude.exists();
        if !had_one {
            make_exe(&cwd_claude);
        }
        let b = t.path().join("b");
        make_exe(&b.join(claude_file_name()));
        let sep = if cfg!(windows) { ";" } else { ":" };
        let mut pv = OsString::from(format!("{sep}.{sep}"));
        pv.push(b.as_os_str());
        c.path_var = Some(pv);
        let got = find_real_claude(&c);
        if !had_one {
            let _ = fs::remove_file(&cwd_claude);
        }
        assert_eq!(got.unwrap(), b.join(claude_file_name()));
    }

    #[cfg(unix)]
    #[test]
    fn nvm_newest_version_folder_wins() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        let nvm = c.home.as_ref().unwrap().join(".nvm/versions/node");
        make_exe(&nvm.join("v20.1.0/bin/claude"));
        make_exe(&nvm.join("v24.21.0/bin/claude"));
        assert_eq!(find_real_claude(&c).unwrap(), nvm.join("v24.21.0/bin/claude"));
    }

    #[test]
    fn local_bin_fallback() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        let p = c.home.as_ref().unwrap().join(".local").join("bin").join(claude_file_name());
        make_exe(&p);
        assert_eq!(find_real_claude(&c).unwrap(), p);
    }

    #[test]
    fn nothing_found_names_places() {
        let t = tempfile::tempdir().unwrap();
        let err = find_real_claude(&ctx(t.path())).unwrap_err();
        assert!(err.contains("PATH"), "{err}");
        assert!(err.contains(".local"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn cmd_shim_on_path_is_ignored() {
        let t = tempfile::tempdir().unwrap();
        let mut c = ctx(t.path());
        let a = t.path().join("a");
        make_exe(&a.join("claude.cmd"));
        c.path_var = Some(a.into_os_string());
        assert!(find_real_claude(&c).is_err());
    }
}
