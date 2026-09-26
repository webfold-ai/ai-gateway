//! Line-delimited JSON stream adapter on top of `transport::StreamingResponse`.
//!
//! `reqwest_streams::JsonArrayStream` parses NDJSON over a reqwest response;
//! on Ptyktos/transport the streaming response shape is different — one chunk
//! per `StreamingResponse::chunk()` call.
//!
//! This adapter bridges that into a `futures::Stream<Item = Result<T, String>>`
//! the SSE handler can render identically to the old `JsonArrayStream` path.
//!
//! ## Phase 4.2 slice 4/2 (production wire)
//!
//! The byte-stream parser (`take_next_record<T>(spill)`) walks the spill,
//! strips SSE `data:` prefixes, respects string + brace escaping, and parses
//! each object into `T`. Tests cover single record, SSE-framed records,
//! split-chunk reassembly, SSE comments, and chunk-byte framing.
//!
//! The production wire uses `futures::pin_mut!` to drive a fresh
//! `chunk()` future on each `poll_next` call — no `pin-project` macro
//! required, no `unsafe` transmute, and the future's borrow only lives
//! inside the `poll_next` scope.

use futures::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use transport::http_client::{Client, StreamingResponse};

/// Find the next complete JSON record starting at index 0 of `spill`.
/// Returns `Some(T)` if found, `None` if more bytes needed.
///
/// Spill is drained in place; a "no record yet" condition leaves the
/// spill contents unchanged so the next chunk's bytes can be appended.
pub fn take_next_record<T>(spill: &mut Vec<u8>) -> Result<Option<T>, String>
where
    T: serde::de::DeserializeOwned,
{
    // Skip leading whitespace / SSE comments.
    while !spill.is_empty() {
        let b = spill[0];
        if b.is_ascii_whitespace() {
            spill.remove(0);
        } else if b == b':' {
            // SSE comment line — skip to next newline.
            if let Some(end) = spill.iter().position(|&x| x == b'\n') {
                spill.drain(..=end);
            } else {
                spill.clear();
                return Ok(None);
            }
        } else {
            break;
        }
    }
    if spill.is_empty() {
        return Ok(None);
    }
    let open = spill[0];
    if open != b'{' && open != b'[' {
        if let Some(end) = spill.iter().position(|&x| x == b'\n') {
            spill.drain(..=end);
            return take_next_record::<T>(spill);
        } else {
            spill.clear();
            return Ok(None);
        }
    }
    let close = if open == b'{' { b'}' } else { b']' };
    let mut depth: i32 = 0;
    let mut in_str = false;
    let mut escape = false;
    for (i, &b) in spill.iter().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                let bytes: Vec<u8> = spill.drain(..=i).collect();
                let s = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
                let s = s.trim_end();
                return serde_json::from_str(s).map(Some).map_err(|e| e.to_string());
            }
        }
    }
    Ok(None)
}

/// Drop the SSE `data:` framing on chunk boundary. The byte stream may begin
/// mid-line so we don't unconditionally strip — only if the chunk itself
/// starts with `data:`.
fn handle_chunk_bytes(spill: &mut Vec<u8>, bytes: Vec<u8>) {
    if bytes.starts_with(b"data:") {
        let mut rest: &[u8] = &bytes[..];
        rest = &rest[5..];
        if rest.first() == Some(&b' ') {
            rest = &rest[1..];
        }
        spill.extend_from_slice(rest);
    } else {
        spill.extend_from_slice(&bytes);
    }
}

/// Production streaming wire. Each `poll_next` re-borrows the inner stream
/// briefly to drive one `chunk()` future. The future is `pin_mut!`-ed on
/// the stack frame, so it doesn't outlive its borrow — no `Box<dyn>` /
/// `'static` gymnastics required.
pub struct NdjsonStream<T> {
    inner: Option<Box<StreamingResponse>>,
    spill: Vec<u8>,
    done: bool,
    _phantom: std::marker::PhantomData<T>,
}

impl<T> NdjsonStream<T>
where
    T: serde::de::DeserializeOwned + Send + 'static,
{
    /// Construct from a finished transport streaming response. The streaming
    /// response must have been returned by
    /// [`transport::http_client::RequestBuilder::send_streaming`].
    pub fn from_transport(stream: StreamingResponse) -> Self {
        Self {
            inner: Some(Box::new(stream)),
            spill: Vec::new(),
            done: false,
            _phantom: std::marker::PhantomData,
        }
    }

    /// Build a stream from a transport request URL, POST-style. Convenience
    /// that mirrors `RequestBuilder::post(...)::send_streaming()` +
    /// adapter construction. Headers are static strings because transport's
    /// `HeaderName::from_static` is the supported constructor.
    pub fn from_post(
        client: &Client,
        url: &str,
        body: Vec<u8>,
        headers: Vec<(&'static str, &'static str)>,
    ) -> Result<Self, String> {
        let mut req = client.post(url);
        for (name, value) in headers {
            req = req.header(
                transport::http_types::HeaderName::from_static(name),
                value,
            );
        }
        let req = req.body(body);
        let stream = futures::executor::block_on(req.send_streaming())
            .map_err(|e| e.to_string())?;
        Ok(Self::from_transport(stream))
    }
}

impl<T> Stream for NdjsonStream<T>
where
    T: serde::de::DeserializeOwned + Send + 'static,
{
    type Item = Result<T, String>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Borrow checker note: `self.inner` is `Option<Box<StreamingResponse>>`
        // — `Box<T>` is `Unpin`, so we can `mem::replace` or `.as_mut()` to
        // get a stable `&mut Box<_>`, then `&mut **inner_box` for the
        // inner stream. That borrow lives only inside this `poll_next`
        // call (because the chunk future is `pin_mut!`-ed on this stack
        // frame).
        let this = &mut *self;
        loop {
            // 1) Try the parser first.
            match take_next_record::<T>(&mut this.spill) {
                Ok(Some(t)) => return Poll::Ready(Some(Ok(t))),
                Ok(None) => {
                    if this.done {
                        return Poll::Ready(None);
                    }
                }
                Err(e) => return Poll::Ready(Some(Err(e))),
            }
            // 2) Drive one chunk() on the inner stream. If pending, return
            //    immediately (the wake register inside chunk() is what
            //    wakes us when the transport stream has more data).
            let inner_box = match this.inner.as_mut() {
                Some(s) => s,
                None => return Poll::Ready(None),
            };
            let inner_stream: &mut StreamingResponse = &mut **inner_box;
            let fut = inner_stream.chunk();
            futures::pin_mut!(fut);
            match fut.poll(cx) {
                Poll::Ready(Ok(Some(bytes))) => {
                    handle_chunk_bytes(&mut this.spill, bytes);
                }
                Poll::Ready(Ok(None)) => {
                    // EOF on the inner stream. Drain the spill once more
                    // in case a final record fits.
                    this.done = true;
                    return match take_next_record::<T>(&mut this.spill) {
                        Ok(Some(t)) => Poll::Ready(Some(Ok(t))),
                        Ok(None) => Poll::Ready(None),
                        Err(e) => Poll::Ready(Some(Err(e))),
                    };
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Some(Err(e))),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Record {
        n: i64,
    }

    #[test]
    fn parses_one_record() {
        let mut spill: Vec<u8> = br#"{"n":1}"#.to_vec();
        let r: Option<Record> = take_next_record(&mut spill).unwrap();
        assert_eq!(r, Some(Record { n: 1 }));
    }

    #[test]
    fn parses_ndjson_with_sse_framing() {
        let mut spill: Vec<u8> = b"data: {\"n\":1}\n\ndata: {\"n\":2}\n\n".to_vec();
        let r1: Option<Record> = take_next_record(&mut spill).unwrap();
        let r2: Option<Record> = take_next_record(&mut spill).unwrap();
        assert_eq!(r1, Some(Record { n: 1 }));
        assert_eq!(r2, Some(Record { n: 2 }));
        let r3: Option<Record> = take_next_record(&mut spill).unwrap();
        assert_eq!(r3, None);
    }

    #[test]
    fn handles_split_chunk_boundary() {
        let mut spill: Vec<u8> = b"{\"n\":1".to_vec();
        // No complete record yet.
        let r: Option<serde_json::Value> = take_next_record(&mut spill).unwrap();
        assert_eq!(r, None);
        // Append the missing rest of the object.
        spill.extend_from_slice(b"}");
        let r: Option<serde_json::Value> = take_next_record(&mut spill).unwrap();
        assert_eq!(r, Some(json!({"n":1})));
    }

    #[test]
    fn ignores_sse_comments_and_blank_lines() {
        let mut spill: Vec<u8> =
            b":this is a comment\n\n{\"n\":42}\n\n:another comment\n".to_vec();
        let r: Option<Record> = take_next_record(&mut spill).unwrap();
        assert_eq!(r, Some(Record { n: 42 }));
    }

    #[test]
    fn handle_chunk_bytes_strips_data_framing() {
        let mut spill: Vec<u8> = Vec::new();
        let bytes = b"data: {\"n\":7}".to_vec();
        handle_chunk_bytes(&mut spill, bytes);
        assert_eq!(spill, b"{\"n\":7}");
    }

    #[test]
    fn handle_chunk_bytes_passes_through_non_framed() {
        let mut spill: Vec<u8> = Vec::new();
        let bytes = b"{\"n\":8}".to_vec();
        handle_chunk_bytes(&mut spill, bytes);
        assert_eq!(spill, b"{\"n\":8}");
    }
}
