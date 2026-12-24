//! The JSON text [`crate::dispatch`] answers, written by the pieces of the wire
//! header's writer: no [`crate::ResponseEnvelope`] (a map of copied names and
//! values) is built for it, and plain runs of the body are copied in one go.

use http::HeaderMap;

use super::header_write::{JsonSink, escape_letter, status_digits, write_headers, write_text};
use super::scan::{has_stop, is_stop};

/// Everything after the body.
const TAIL: &[u8] = concat!(
    "\",\"metadata\":{\"version\":\"",
    env!("CARGO_PKG_VERSION"),
    "\"}}"
)
.as_bytes();

/// Where the status digits stand.
const STATUS_AT: usize = "{\"status\":".len();

/// A text that grows fallibly.
struct TextSink {
    text: Vec<u8>,
    /// There was no memory for a piece: what `text` holds is no JSON.
    failed: bool,
}

impl TextSink {
    /// [`JsonSink::put`] of a piece there is no room for yet.
    #[cold]
    fn grow(&mut self, data: &[u8]) {
        if self.text.try_reserve(data.len()).is_ok() {
            self.text.extend_from_slice(data);
        } else {
            self.failed = true;
        }
    }
}

impl JsonSink for TextSink {
    #[inline]
    fn put(&mut self, data: &[u8]) {
        if data.len() > self.text.capacity() - self.text.len() {
            self.grow(data);
        } else {
            self.text.extend_from_slice(data);
        }
    }
}

/// Body bytes that are looked at in one go.
const CHUNK: usize = 32;

/// How a byte stands in a JSON string: itself, or the letter after a backslash,
/// and how many bytes that makes.  A control character without a letter gets
/// more of them than any chunk has.
const WRITTEN: [[u8; 2]; 256] = {
    let mut written = [[0; 2]; 256];
    let mut byte = u8::MIN;
    loop {
        written[byte as usize] = match escape_letter(byte) {
            _ if !is_stop::<false>(byte) => [byte, 1],
            b'u' => [b'u', u8::MAX],
            letter => [letter, 2],
        };
        if byte == u8::MAX {
            break written;
        }
        byte += 1;
    }
};

/// Write the text of the body, UTF-8, as that of a JSON string.
///
/// The usual body is JSON itself, with a quote every few bytes: runs too short
/// to look for their ends, as [`write_text`] does.  A chunk with something to
/// escape is rewritten byte by byte without a branch, one with nothing is
/// copied.
fn write_body(sink: &mut TextSink, body: &[u8]) {
    let (chunks, rest) = body.as_chunks::<CHUNK>();
    for chunk in chunks {
        if has_stop::<false, CHUNK>(chunk) {
            write_escaped(sink, chunk);
        } else {
            sink.put(chunk);
        }
    }
    write_escaped(sink, rest);
}

/// [`write_body`] of [`CHUNK`] bytes at most.
fn write_escaped(sink: &mut TextSink, bytes: &[u8]) {
    let mut text = [0; 2 * CHUNK];
    let mut len = 0;
    for &byte in bytes {
        let [letter, width] = WRITTEN[usize::from(byte)];
        // The remainders are the indices themselves, without a bounds check.
        text[len % (2 * CHUNK)] = b'\\';
        len += usize::from(width);
        text[(len - 1) % (2 * CHUNK)] = letter;
    }
    if len > text.len() {
        return write_text::<_, false>(sink, bytes);
    }
    // A copy of a fixed length, and less of it: no call.
    let end = sink.text.len() + len;
    sink.put(&text);
    sink.text.truncate(end);
}

/// What `serde_json::to_string` makes of the envelope of this response, or
/// `None` without the memory for it.  A body that is not UTF-8 is `""`.
pub fn envelope_text(status: u16, headers: &HeaderMap, body: &[u8]) -> Option<String> {
    let body = std::str::from_utf8(body).unwrap_or_default().as_bytes();
    let mut sink = TextSink {
        text: Vec::new(),
        failed: false,
    };
    // Room for the usual headers, and for a body that is JSON itself: it gains
    // a backslash per quote.
    let room = 512 + body.len() + body.len() / 4;
    sink.text.try_reserve_exact(room).ok()?;
    let mut head = *b"{\"status\":000,\"headers\":{";
    head[STATUS_AT..STATUS_AT + 3].copy_from_slice(&status_digits(status));
    sink.put(&head);
    write_headers(&mut sink, headers);
    sink.put(b"},\"body\":\"");
    write_body(&mut sink, body);
    sink.put(TAIL);
    if sink.failed {
        return None;
    }
    // Always UTF-8: header values are written as such, and an escape only
    // replaces ASCII.
    String::from_utf8(sink.text).ok()
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::{HeaderValue, header};
    use rstest::rstest;

    use super::*;
    use crate::internal::response_envelope;

    /// Every kind of header the envelope tells apart: one value, several, bytes
    /// past ASCII, a quote.
    fn some_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        for cookie in ["a=1; Path=/", "b=\"2\"", "c=3"] {
            headers.append(header::SET_COOKIE, HeaderValue::from_static(cookie));
        }
        let name = "attachment; filename=\"한글 é\".txt\"";
        let name = HeaderValue::from_bytes(name.as_bytes()).unwrap();
        headers.insert(header::CONTENT_DISPOSITION, name);
        headers.insert("x-empty", HeaderValue::from_static(""));
        headers
    }

    /// The control characters, and everything else below `0x80`.
    const ASCII: [u8; 128] = {
        let mut ascii = [0; 128];
        let mut byte = 0;
        while byte < 128 {
            ascii[byte as usize] = byte;
            byte += 1;
        }
        ascii
    };

    /// Byte for byte what `serde_json` writes for the typed envelope.
    #[rstest]
    #[case::empty(b"")]
    #[case::plain(b"pong")]
    #[case::ascii(&ASCII)]
    #[case::json(br#"{"items":[{"name":"a\\b","path":"C:\\"}],"ok":true}"#)]
    #[case::controls(b"\x00\x01\x08\t\n\x0b\x0c\r\x1f\x7f/")]
    #[case::korean("한글 \u{1F600} \"é\"\n".as_bytes())]
    #[case::not_utf8(b"\x89PNG\r\n")]
    #[case::cut_off("한".as_bytes().split_at(2).0)]
    fn is_the_text_of_the_typed_envelope(#[case] body: &'static [u8]) {
        // Miri takes minutes for a hundred kilobytes.
        let long = if cfg!(miri) { 9 } else { 1000 };
        for headers in [HeaderMap::new(), some_headers()] {
            for (status, repeat) in [(200, 1), (404, long / 9), (999, long)] {
                let body = body.repeat(repeat);
                let text = envelope_text(status, &headers, &body).unwrap();
                let response = (status, headers.clone(), Bytes::from(body));
                let typed = response_envelope(response).unwrap();
                assert_eq!(text, serde_json::to_string(&typed).unwrap());
            }
        }
    }
}
