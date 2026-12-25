//! The frames of RFC 6455 (5.2) as a client writes and reads them. The other end is the
//! WebSocket of the app.

use std::borrow::Cow;
use std::mem::take;

use super::Kind;

/// The opcode of every frame of a message but the first.
pub(super) const CONTINUATION: u8 = 0;

/// In the first byte: this is the last frame of its message.
const LAST: u8 = 0x80;

/// In the second byte: a mask follows.
const MASKED: u8 = 0x80;

/// In the second byte, in place of a length up to 125: the length follows in two bytes.
const LEN_16: u8 = 0x7E;

/// The same in eight bytes.
const LEN_64: u8 = 0x7F;

/// The most that comes before the payload of a frame.
pub(super) const HEAD_BYTES: usize = 14;

/// Appends a frame to `to`.
pub(super) fn write(to: &mut Vec<u8>, opcode: u8, last: bool, payload: &[u8]) {
    to.push(if last { LAST | opcode } else { opcode });
    if let Ok(len @ 0..LEN_16) = u8::try_from(payload.len()) {
        to.push(MASKED | len);
    } else if let Ok(len) = u16::try_from(payload.len()) {
        to.push(MASKED | LEN_16);
        to.extend_from_slice(&len.to_be_bytes());
    } else {
        to.push(MASKED | LEN_64);
        to.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    // A server insists on a mask. This one leaves the payload as it is.
    to.extend_from_slice(&[0; 4]);
    to.extend_from_slice(payload);
}

/// Where the payload starts in a frame without a mask.
fn head_len(second_byte: u8) -> usize {
    match second_byte {
        LEN_16 => 4,
        LEN_64 => 10,
        _ => 2,
    }
}

/// The length of the frame that `bytes` begin. While its head is incomplete, one more than
/// there are.
fn frame_len(bytes: &[u8]) -> usize {
    let known = bytes.split_first_chunk().and_then(|(&[_, len], rest)| {
        let payload = match len {
            LEN_16 => u16::from_be_bytes(*rest.first_chunk()?).into(),
            LEN_64 => u64::from_be_bytes(*rest.first_chunk()?),
            len => len.into(),
        };
        let payload = usize::try_from(payload).unwrap_or(usize::MAX);
        Some(payload.saturating_add(head_len(len)))
    });
    known.unwrap_or(bytes.len() + 1)
}

/// Finds messages in what a server writes, piece by piece.
#[derive(Debug)]
pub(super) struct Reader {
    /// A frame whose end has not come yet.
    frame: Vec<u8>,
    /// The frames so far of a message whose last one has not come yet, and what it is.
    message: Vec<u8>,
    kind: Kind,
}

impl Reader {
    pub(super) const fn new() -> Self {
        Self {
            frame: Vec::new(),
            message: Vec::new(),
            kind: Kind::Text,
        }
    }

    /// Reads up to the end of a message, which goes to `deliver`. Answers the number of
    /// bytes this took, all of them when no message ends there, and the answer of
    /// `deliver`.
    pub(super) fn read<T>(
        &mut self,
        bytes: &[u8],
        deliver: impl FnOnce(Kind, &[u8]) -> T,
    ) -> (usize, Option<T>) {
        let mut read = 0;
        while read < bytes.len() {
            let (taken, frame) = self.frame(&bytes[read..]);
            read += taken;
            let Some(frame) = frame else { break };
            let payload = &frame[head_len(frame[1])..];
            let last = frame[0] & LAST != 0;
            match Kind::from_opcode(frame[0] & 0x0f) {
                Some(kind) if last => return (read, Some(deliver(kind, payload))),
                Some(kind) => self.kind = kind,
                None => {}
            }
            self.message.extend_from_slice(payload);
            if last {
                let message = take(&mut self.message);
                return (read, Some(deliver(self.kind, &message)));
            }
        }
        (read, None)
    }

    /// The next frame, unless its end has not come yet, and how many of the `bytes` belong
    /// to it.
    fn frame<'a>(&mut self, bytes: &'a [u8]) -> (usize, Option<Cow<'a, [u8]>>) {
        if self.frame.is_empty()
            && let Some(frame) = bytes.get(..frame_len(bytes))
        {
            return (frame.len(), Some(Cow::Borrowed(frame)));
        }
        let mut taken = 0;
        loop {
            let missing = frame_len(&self.frame) - self.frame.len();
            if missing == 0 {
                return (taken, Some(Cow::Owned(take(&mut self.frame))));
            }
            let more = missing.min(bytes.len() - taken);
            if more == 0 {
                return (taken, None);
            }
            self.frame.reserve(missing);
            self.frame.extend_from_slice(&bytes[taken..taken + more]);
            taken += more;
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A frame as a server writes it: like a client, only without the mask.
    fn served(opcode: u8, last: bool, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        write(&mut frame, opcode, last, payload);
        frame[1] &= !MASKED;
        let mask = head_len(frame[1]);
        frame.drain(mask..mask + 4);
        frame
    }

    /// Reads all of `stream` in pieces of `size` bytes.
    fn messages(stream: &[u8], size: usize) -> Vec<(Kind, Vec<u8>)> {
        let mut reader = Reader::new();
        let mut messages = Vec::new();
        for mut piece in stream.chunks(size) {
            while !piece.is_empty() {
                let (read, message) = reader.read(piece, |kind, payload| (kind, payload.to_vec()));
                assert!(read > 0);
                piece = &piece[read..];
                messages.extend(message);
            }
        }
        assert!(reader.frame.is_empty() && reader.message.is_empty());
        messages
    }

    #[rstest]
    #[case::short(125, &[0x82, 0xFD])]
    #[case::medium(126, &[0x82, 0xFE, 0, 126])]
    #[case::long(65_536, &[0x82, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0])]
    fn a_frame_says_how_long_it_is(#[case] len: usize, #[case] head: &[u8]) {
        let payload = vec![7; len];
        let mut frame = Vec::new();
        write(&mut frame, Kind::Binary as u8, true, &payload);
        assert_eq!(frame, [head, &[0; 4], &payload].concat());
    }

    /// However a stream is cut, the same messages come out of it, and a control frame may
    /// come between the parts of a message.
    #[rstest]
    fn messages_come_out_of_any_pieces(#[values(1, 2, 3, 7, 200, 70_000, usize::MAX)] size: usize) {
        let long = vec![1; 70_000];
        let stream = [
            served(1, true, b"one"),
            served(2, true, b""),
            served(2, false, b"in "),
            served(9, true, b"ping"),
            served(CONTINUATION, false, b"three "),
            served(CONTINUATION, true, b"parts"),
            served(2, true, &[5; 300]),
            served(2, true, &long),
            served(8, true, b"\x03\xe8bye"),
        ]
        .concat();
        assert_eq!(
            messages(&stream, size),
            [
                (Kind::Text, b"one".to_vec()),
                (Kind::Binary, Vec::new()),
                (Kind::Ping, b"ping".to_vec()),
                (Kind::Binary, b"in three parts".to_vec()),
                (Kind::Binary, vec![5; 300]),
                (Kind::Binary, long),
                (Kind::Close, b"\x03\xe8bye".to_vec()),
            ]
        );
    }
}
