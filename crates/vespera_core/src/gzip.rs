//! Deterministic gzip (RFC 1952) for the documents `vespera!` serves.
//!
//! `vespera_macro` compresses the OpenAPI spec and the Swagger UI / ReDoc
//! pages at compile time; the runtime compresses a `merge = [...]` spec once,
//! on its first gzip request. Both go through [`gzip`], whose output depends
//! on the input bytes only: a fixed compression level ([`LEVEL`]), no file
//! name, no modification time (`MTIME = 0`) and the "unknown" operating
//! system byte. The same document therefore compresses to the same bytes on
//! every build and platform, so the compressed sidecar `vespera!` writes does
//! not churn (cargo's rebuild detection, the content-addressed file names) and
//! its `ETag` survives a rebuild.

/// The deflate level: zlib's default trade-off (`6`).
pub const LEVEL: u8 = 6;

/// The 10-byte member header: magic, `CM = 8` (deflate), no flags,
/// `MTIME = 0`, `XFL = 0`, `OS = 255` (unknown).
const HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];

/// `data` as a single gzip member (see the module docs).
#[must_use]
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let deflated = miniz_oxide::deflate::compress_to_vec(data, LEVEL);
    let mut out = Vec::with_capacity(HEADER.len() + deflated.len() + 8);
    out.extend_from_slice(&HEADER);
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    // ISIZE is the input length modulo 2^32 (RFC 1952 §2.3.1).
    #[allow(clippy::cast_possible_truncation)]
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// The reflected CRC-32 (polynomial `0xEDB88320`) lookup table.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        #[allow(clippy::cast_possible_truncation)]
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// CRC-32 of `data` (the gzip trailer's checksum, RFC 1952 §8).
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &byte| {
        CRC_TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use rstest::rstest;

    use super::*;

    /// Inflate one gzip member, checking its header and trailer.
    fn gunzip(member: &[u8]) -> Vec<u8> {
        assert_eq!(member[..10], HEADER);
        let (body, trailer) = member[10..].split_at(member.len() - 18);
        let data = miniz_oxide::inflate::decompress_to_vec(body).unwrap();
        assert_eq!(trailer[..4], crc32(&data).to_le_bytes());
        assert_eq!(
            trailer[4..],
            u32::try_from(data.len()).unwrap().to_le_bytes()
        );
        data
    }

    /// The published CRC-32 check value and edge inputs.
    #[rstest]
    #[case::empty(b"", 0)]
    #[case::check(b"123456789", 0xcbf4_3926)]
    #[case::fox(b"The quick brown fox jumps over the lazy dog", 0x414f_a339)]
    fn crc32_matches_the_reference(#[case] data: &[u8], #[case] crc: u32) {
        assert_eq!(crc32(data), crc);
    }

    #[rstest]
    #[case::empty(&b""[..])]
    #[case::text(&b"{\"openapi\":\"3.1.0\"}"[..])]
    #[case::repetitive(vec![b'a'; 100_000].leak())]
    fn round_trips(#[case] data: &[u8]) {
        assert_eq!(gunzip(&gzip(data)), data);
    }

    /// Pinned bytes: the output must not change with the platform, the build
    /// or the time of day (no `MTIME`), or every compressed sidecar churns.
    #[test]
    fn output_is_deterministic_and_pinned() {
        // Repetitive, so deflate emits Huffman blocks (a short input is stored).
        let data = "{\"openapi\":\"3.1.0\",\"info\":{\"title\":\"x\"}}".repeat(8);
        let data = data.as_bytes();
        let first = gzip(data);
        assert_eq!(first, gzip(data));
        let hex = first.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
        insta::assert_snapshot!("gzip_pinned_bytes", hex);
    }
}
