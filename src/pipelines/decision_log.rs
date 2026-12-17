//! Durable routing-decision log in iotaDB, over its RESP face.
//!
//! Every request the switchyard routes is written to iotaDB, so the log survives a gateway restart
//! (the state is not in this process) and an iotaDB restart (its RESP face journals every mutation
//! and fsyncs before replying, see iotaDB's `resp_durable`). Three keys:
//!
//! * `gateway:decision:seq`: `INCR`ed once per request; the value is the request's sequence number,
//!   monotonic across gateway restarts.
//! * `gateway:decision:<seq>`: the decision as JSON (`model`, `why`, `verdict`, `text`). One key per
//!   decision: the journal writes a key's whole value, so one growing list would cost O(n) per append.
//! * `gateway:routes`: a hash of per-model route counts (`HINCRBY`).
//!
//! Off unless `IOTADB_RESP_ADDR` is set. Fail-open: an unreachable iotaDB is logged and the request
//! is served anyway; the caller sees no sequence number (`x-gateway-decision-seq` is absent).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use wirefold::codec::syntax::{Atom, Surface, SyntaxTerm, render_surface};

const DEADLINE: Duration = Duration::from_millis(500);

/// The decision being recorded.
pub struct Decision<'a> {
    pub model: &'a str,
    pub why: &'a str,
    pub verdict: &'a str,
    pub text: &'a str,
}

/// One RESP2 reply, reduced to what these commands return.
#[derive(Debug, PartialEq)]
enum Reply {
    Int(i64),
    Simple(String),
    Bulk(Option<Vec<u8>>),
}

fn encode(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", parts.len()).into_bytes();
    for p in parts {
        out.extend_from_slice(format!("${}\r\n", p.len()).as_bytes());
        out.extend_from_slice(p);
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn read_reply<R: BufRead>(r: &mut R) -> Result<Reply, String> {
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    let line = line.trim_end_matches(['\r', '\n']);
    let (tag, rest) = line.split_at(line.len().min(1));
    match tag {
        ":" => rest.parse().map(Reply::Int).map_err(|e| e.to_string()),
        "+" => Ok(Reply::Simple(rest.to_string())),
        "-" => Err(format!("iotaDB error: {rest}")),
        "$" => {
            let n: i64 = rest
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?;
            if n < 0 {
                return Ok(Reply::Bulk(None));
            }
            let mut buf = vec![0u8; n as usize + 2];
            r.read_exact(&mut buf).map_err(|e| e.to_string())?;
            buf.truncate(n as usize);
            Ok(Reply::Bulk(Some(buf)))
        }
        other => Err(format!("unexpected RESP reply tag {other:?}")),
    }
}

/// A short-lived RESP connection with a hard deadline on connect, read and write.
struct Conn {
    reader: BufReader<TcpStream>,
}

impl Conn {
    fn open(addr: &str) -> Result<Self, String> {
        let sock = addr
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or_else(|| format!("no address for {addr}"))?;
        let stream = TcpStream::connect_timeout(&sock, DEADLINE).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(DEADLINE))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(DEADLINE))
            .map_err(|e| e.to_string())?;
        Ok(Conn {
            reader: BufReader::new(stream),
        })
    }

    fn call(&mut self, parts: &[&[u8]]) -> Result<Reply, String> {
        self.reader
            .get_mut()
            .write_all(&encode(parts))
            .map_err(|e| e.to_string())?;
        read_reply(&mut self.reader)
    }
}

fn render(d: &Decision<'_>) -> String {
    // Seam B: the decision log is a store, so every field passes the one function here, at the
    // last point before it is written. `text` is the request's own words - the field that
    // would otherwise carry a pasted credential onto disk.
    let redact = crate::redact::redact;
    let field = |k: &str, v: &str| (k.to_string(), SyntaxTerm::B(Atom::Str(redact(v))));
    let term = SyntaxTerm::Bu(vec![
        field("model", d.model),
        field("why", d.why),
        field("verdict", d.verdict),
        field("text", d.text),
    ]);
    render_surface(&term, Surface::Json)
}

/// Record one decision; returns its sequence number. Blocking: call from `spawn_blocking`.
pub fn record(addr: &str, d: &Decision<'_>) -> Result<i64, String> {
    let mut c = Conn::open(addr)?;
    let Reply::Int(seq) = c.call(&[b"INCR", b"gateway:decision:seq"])? else {
        return Err("INCR did not return an integer".into());
    };
    let key = format!("gateway:decision:{seq}");
    let body = render(d);
    c.call(&[b"SET", key.as_bytes(), body.as_bytes()])?;
    c.call(&[b"HINCRBY", b"gateway:routes", d.model.as_bytes(), b"1"])?;
    Ok(seq)
}

/// The current sequence number (decisions recorded so far), for the startup log line.
pub fn current_seq(addr: &str) -> Result<i64, String> {
    let mut c = Conn::open(addr)?;
    match c.call(&[b"GET", b"gateway:decision:seq"])? {
        Reply::Bulk(None) => Ok(0),
        Reply::Bulk(Some(v)) => String::from_utf8_lossy(&v)
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string()),
        other => Err(format!("unexpected reply {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_resp_array_of_bulk_strings() {
        assert_eq!(
            encode(&[b"INCR", b"k"]),
            b"*2\r\n$4\r\nINCR\r\n$1\r\nk\r\n".to_vec()
        );
    }

    #[test]
    fn reads_integer_simple_bulk_and_nil_replies() {
        let mut r = BufReader::new(&b":42\r\n+OK\r\n$3\r\nabc\r\n$-1\r\n"[..]);
        assert_eq!(read_reply(&mut r), Ok(Reply::Int(42)));
        assert_eq!(read_reply(&mut r), Ok(Reply::Simple("OK".into())));
        assert_eq!(read_reply(&mut r), Ok(Reply::Bulk(Some(b"abc".to_vec()))));
        assert_eq!(read_reply(&mut r), Ok(Reply::Bulk(None)));
    }

    #[test]
    fn an_error_reply_is_an_error_not_a_value() {
        let mut r = BufReader::new(&b"-ERR wrong type\r\n"[..]);
        assert!(read_reply(&mut r).is_err());
    }

    #[test]
    fn the_record_is_json_with_the_text_escaped() {
        let s = render(&Decision {
            model: "m",
            why: "w",
            verdict: "serve",
            text: "say \"hi\"\n",
        });
        assert!(s.contains("\"model\""), "{s}");
        assert!(s.contains("say \\\"hi\\\"\\n"), "{s}");
    }

    #[test]
    fn a_recorded_decision_is_redacted_before_it_is_stored() {
        let token = format!("sk-{}", "SYNTHETIC0000000000000000");
        let text = format!("the caller pasted {token} here");
        let rendered = render(&Decision {
            model: "m",
            why: "w",
            verdict: "v",
            text: &text,
        });
        assert!(!rendered.contains(&token), "{rendered}");
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
    }

    #[test]
    fn an_unreachable_iotadb_is_an_error_quickly() {
        let t = std::time::Instant::now();
        assert!(
            record(
                "127.0.0.1:1",
                &Decision {
                    model: "m",
                    why: "w",
                    verdict: "v",
                    text: "t"
                }
            )
            .is_err()
        );
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
