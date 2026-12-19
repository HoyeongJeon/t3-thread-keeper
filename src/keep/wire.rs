//! The connection between a wrapper and a keeper (127.0.0.1 only).
//!
//! A client opens with one line, `T3RC1 <op> <token>[ <flags>]`. For attach the
//! keeper answers `T3RC1 ok` and then sends frames; the client sends T3's raw
//! stdin bytes. Handback and stop are answered with `T3RC1 done` when finished;
//! until then the keeper sends `T3RC1 wait` lines at least every
//! `WAIT_EVERY`, which is how the client tells a busy keeper from a hung one.
//! Handback, stop, `wait` and `done` must never change: an old keeper still
//! running after an update has to understand a new wrapper.

use std::io::{self, Read, Write};

pub const OK: &[u8] = b"T3RC1 ok\n";
pub const DONE: &[u8] = b"T3RC1 done\n";
pub const WAIT: &[u8] = b"T3RC1 wait\n";
/// How often a keeper working on a handback or stop says it is still alive.
pub const WAIT_EVERY: std::time::Duration = std::time::Duration::from_millis(250);
pub const FRAME_STDOUT: u8 = b'D';
pub const FRAME_STDERR: u8 = b'R';
pub const FRAME_EXIT: u8 = b'E';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Attach,
    Handback,
    Stop { now: bool, close: bool },
}

pub fn hello_line(op: &Op, token: &str) -> Vec<u8> {
    match op {
        Op::Attach => format!("T3RC1 attach {token}\n"),
        Op::Handback => format!("T3RC1 handback {token}\n"),
        Op::Stop { now, close } => {
            let mut flags = Vec::new();
            if *now {
                flags.push("now");
            }
            if *close {
                flags.push("close");
            }
            let flags = if flags.is_empty() { "-".to_string() } else { flags.join(",") };
            format!("T3RC1 stop {token} {flags}\n")
        }
    }
    .into_bytes()
}

pub fn parse_hello(line: &[u8]) -> Option<(Op, String)> {
    let text = std::str::from_utf8(line).ok()?.trim_end_matches(['\n', '\r']);
    let mut parts = text.split(' ');
    if parts.next()? != "T3RC1" {
        return None;
    }
    let op = parts.next()?;
    let token = parts.next()?.to_string();
    let op = match op {
        "attach" => Op::Attach,
        "handback" => Op::Handback,
        "stop" => {
            let flags = parts.next().unwrap_or("-");
            Op::Stop { now: flags.split(',').any(|f| f == "now"), close: flags.split(',').any(|f| f == "close") }
        }
        _ => return None,
    };
    Some((op, token))
}

/// Reads one handshake line a byte at a time: a buffered reader would also
/// swallow the bytes that follow it on the same connection.
pub fn read_line_unbuffered<R: Read>(r: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while line.len() < max {
        match r.read(&mut b) {
            Ok(0) => break,
            Ok(_) => {
                line.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(line)
}

pub fn no_line(reason: &str) -> Vec<u8> {
    format!("T3RC1 no {reason}\n").into_bytes()
}

pub fn write_frame<W: Write>(w: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

/// `Ok(None)` at a clean end before a frame starts; an error for a frame cut off.
pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "frame header cut off")),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

pub fn token() -> String {
    crate::relay::new_request_id()[crate::relay::OUR_ID_PREFIX.len()..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    #[test]
    fn hello_round_trip() {
        let tok = "ab".repeat(16);
        for op in [Op::Attach, Op::Handback, Op::Stop { now: false, close: true }, Op::Stop { now: true, close: false }] {
            let line = hello_line(&op, &tok);
            assert!(line.ends_with(b"\n"));
            assert!(line.starts_with(b"T3RC1 "));
            assert_eq!(parse_hello(&line), Some((op, tok.clone())));
        }
        assert_eq!(parse_hello(b"T3RC1 attach wrong\n"), Some((Op::Attach, "wrong".into())));
        assert_eq!(parse_hello(b"hello\n"), None);
        assert_eq!(parse_hello(b"T3RC2 attach x\n"), None);
        assert_eq!(parse_hello(b"T3RC1 fly x\n"), None);
        assert_eq!(hello_line(&Op::Handback, "t"), b"T3RC1 handback t\n".to_vec());
        assert_eq!(DONE, b"T3RC1 done\n");
    }

    #[test]
    fn frames_round_trip() {
        let big: Vec<u8> = (0..1_048_576u32).map(|i| i as u8).collect();
        let mut buf = Vec::new();
        write_frame(&mut buf, FRAME_STDOUT, &big).unwrap();
        write_frame(&mut buf, FRAME_STDERR, b"err").unwrap();
        write_frame(&mut buf, FRAME_EXIT, &(-1i32).to_be_bytes()).unwrap();
        let mut r = Cursor::new(buf);
        assert_eq!(read_frame(&mut r).unwrap(), Some((FRAME_STDOUT, big)));
        assert_eq!(read_frame(&mut r).unwrap(), Some((FRAME_STDERR, b"err".to_vec())));
        assert_eq!(read_frame(&mut r).unwrap(), Some((FRAME_EXIT, (-1i32).to_be_bytes().to_vec())));
        assert_eq!(read_frame(&mut r).unwrap(), None);
        assert!(read_frame(&mut Cursor::new(vec![b'D', 0, 0])).is_err());
        assert!(read_frame(&mut Cursor::new(vec![b'D', 0, 0, 0, 5, 1])).is_err());
    }

    #[test]
    fn line_read_leaves_the_rest() {
        let mut r = Cursor::new(b"T3RC1 ok\nDxyz".to_vec());
        assert_eq!(read_line_unbuffered(&mut r, 512).unwrap(), b"T3RC1 ok\n");
        let mut rest = Vec::new();
        r.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"Dxyz");
    }

    #[test]
    fn token_shape() {
        let t = token();
        assert_eq!(t.len(), 32);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(t, token());
    }
}
