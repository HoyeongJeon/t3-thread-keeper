//! Whether to inject the remote_control request into this run.
//!
//! T3 also runs the binary for capability probes (with
//! --no-session-persistence or ENABLE_CLAUDEAI_MCP_SERVERS=false). Those must
//! not register Remote Control sessions, so they are skipped.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub stream_json: bool,
    pub probe: bool,
    pub disabled: bool,
    pub inject: bool,
}

pub fn decide(args_joined: &str, enable_claudeai_mcp: Option<&str>, disabled_file_exists: bool) -> Decision {
    let stream_json = args_joined.contains("--input-format stream-json")
        || args_joined.contains("--input-format=stream-json");
    let probe = args_joined.contains("--no-session-persistence") || enable_claudeai_mcp == Some("false");
    Decision {
        stream_json,
        probe,
        disabled: disabled_file_exists,
        inject: stream_json && !probe && !disabled_file_exists,
    }
}

/// The Claude session a run belongs to, from `--session-id`/`--resume`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionArg {
    pub id: String,
    pub resume: bool,
}

fn looks_like_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

pub fn session_arg(args: &[String]) -> Option<SessionArg> {
    for (i, a) in args.iter().enumerate() {
        for (flag, resume) in [("--session-id", false), ("--resume", true)] {
            let value = if a == flag {
                args.get(i + 1).map(String::as_str)
            } else {
                a.strip_prefix(flag).and_then(|rest| rest.strip_prefix('='))
            };
            if let Some(v) = value.filter(|v| looks_like_uuid(v)) {
                return Some(SessionArg { id: v.to_string(), resume });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = "--output-format stream-json --input-format stream-json";

    #[test]
    fn stream_json_session_injects() {
        let d = decide(STREAM, None, false);
        assert!(d.stream_json && !d.probe && !d.disabled && d.inject);
    }

    #[test]
    fn equals_form_counts_as_stream_json() {
        assert!(decide("--input-format=stream-json", None, false).inject);
    }

    #[test]
    fn no_session_persistence_is_a_probe() {
        let d = decide(&format!("{STREAM} --no-session-persistence"), None, false);
        assert!(d.probe && !d.inject);
    }

    #[test]
    fn mcp_env_false_is_a_probe() {
        let d = decide(STREAM, Some("false"), false);
        assert!(d.probe && !d.inject);
        assert!(decide(STREAM, Some("true"), false).inject);
    }

    #[test]
    fn disabled_file_stops_injection() {
        let d = decide(STREAM, None, true);
        assert!(d.disabled && !d.inject);
    }

    #[test]
    fn version_call_does_not_inject() {
        assert!(!decide("--version", None, false).inject);
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    const U: &str = "11111111-2222-3333-4444-555555555555";

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn session_arg_all_spellings() {
        let eq = format!("--session-id={U}");
        let got = session_arg(&args(&["--verbose", &eq])).unwrap();
        assert_eq!((got.id.as_str(), got.resume), (U, false));
        let got = session_arg(&args(&["--session-id", U])).unwrap();
        assert_eq!((got.id.as_str(), got.resume), (U, false));
        let r = format!("--resume={U}");
        let got = session_arg(&args(&[&r])).unwrap();
        assert_eq!((got.id.as_str(), got.resume), (U, true));
        let got = session_arg(&args(&["--resume", U, "--x"])).unwrap();
        assert_eq!((got.id.as_str(), got.resume), (U, true));
    }

    #[test]
    fn session_arg_ignores_others() {
        assert!(session_arg(&args(&["--resume-session-at", U])).is_none());
        assert!(session_arg(&args(&["--resume=not-a-uuid"])).is_none());
        assert!(session_arg(&args(&["--resume"])).is_none());
        assert!(session_arg(&args(&["--session-id=11111111-2222-3333-4444-55555555555z"])).is_none());
        assert!(session_arg(&args(&[])).is_none());
    }
}
