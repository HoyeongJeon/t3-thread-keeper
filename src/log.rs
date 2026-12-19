//! Log file next to the executable. Logging never fails the session: every
//! error is ignored.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 1_048_576;

pub struct Logger {
    path: PathBuf,
}

impl Logger {
    pub fn new(exe_dir: &Path) -> Logger {
        Logger { path: exe_dir.join("logs").join("t3-thread-keeper.log") }
    }

    pub fn log(&self, msg: &str) {
        let _ = self.try_log(msg);
    }

    fn try_log(&self, msg: &str) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(&self.path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
            let old = self.path.with_extension("log.old");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&self.path, &old);
        }
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = format!("{stamp} {msg}\n");
        // One write per line so concurrent writers (wrapper and its threads) do
        // not interleave inside a line.
        OpenOptions::new().create(true).append(true).open(&self.path)?.write_all(line.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn is_stamped(line: &str, msg: &str) -> bool {
        // yyyy-MM-dd HH:mm:ss.fff <msg>
        let b = line.as_bytes();
        let digits = |r: std::ops::Range<usize>| r.into_iter().all(|i| b[i].is_ascii_digit());
        line.len() == 24 + msg.len()
            && digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10)
            && b[10] == b' ' && digits(11..13) && b[13] == b':' && digits(14..16) && b[16] == b':'
            && digits(17..19) && b[19] == b'.' && digits(20..23) && b[23] == b' '
            && &line[24..] == msg
    }

    #[test]
    fn writes_stamped_line_and_creates_folder() {
        let t = tempfile::tempdir().unwrap();
        Logger::new(t.path()).log("hello");
        let text = fs::read_to_string(t.path().join("logs").join("t3-thread-keeper.log")).unwrap();
        assert!(text.ends_with('\n'));
        assert!(is_stamped(text.trim_end_matches('\n'), "hello"), "{text:?}");
    }

    #[test]
    fn rotates_over_one_megabyte() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("logs");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("t3-thread-keeper.log"), vec![b'x'; 1_048_577]).unwrap();
        fs::write(dir.join("t3-thread-keeper.log.old"), b"older").unwrap();
        Logger::new(t.path()).log("fresh");
        assert_eq!(fs::metadata(dir.join("t3-thread-keeper.log.old")).unwrap().len(), 1_048_577);
        let text = fs::read_to_string(dir.join("t3-thread-keeper.log")).unwrap();
        assert!(is_stamped(text.trim_end_matches('\n'), "fresh"), "{text:?}");
    }

    #[test]
    fn unwritable_location_does_not_panic() {
        let t = tempfile::tempdir().unwrap();
        // A file where the logs folder should be makes every write fail.
        fs::write(t.path().join("logs"), b"not a folder").unwrap();
        Logger::new(t.path()).log("ignored");
    }
}
