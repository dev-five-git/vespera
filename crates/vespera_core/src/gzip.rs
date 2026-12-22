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

/// The reflected CRC-32 (polynomial `0xEDB88320`) slicing-by-8 tables:
/// `CRC_TABLES[0]` is the classic byte table, and `CRC_TABLES[k][n]` is the
/// CRC of byte `n` followed by `k` zero bytes, so eight input bytes fold in
/// with eight independent lookups instead of eight dependent ones.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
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
        tables[0][n] = c;
        n += 1;
    }
    let mut slice = 1;
    while slice < 8 {
        let mut n = 0;
        while n < 256 {
            let previous = tables[slice - 1][n];
            tables[slice][n] = (previous >> 8) ^ tables[0][(previous & 0xff) as usize];
            n += 1;
        }
        slice += 1;
    }
    tables
};

/// CRC-32 of `data` (the gzip trailer's checksum, RFC 1952 §8).
///
/// Slicing-by-8: the bulk of `data` is folded eight bytes per step. On the
/// 200 KiB spec of the example app this is about 4x the byte-at-a-time loop
/// (`gzip_micro_bench`), which was 17% of the time `gzip` took.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    let (chunks, rest) = data.as_chunks::<8>();
    for chunk in chunks {
        let low = crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC_TABLES[7][(low & 0xff) as usize]
            ^ CRC_TABLES[6][((low >> 8) & 0xff) as usize]
            ^ CRC_TABLES[5][((low >> 16) & 0xff) as usize]
            ^ CRC_TABLES[4][(low >> 24) as usize]
            ^ CRC_TABLES[3][(high & 0xff) as usize]
            ^ CRC_TABLES[2][((high >> 8) & 0xff) as usize]
            ^ CRC_TABLES[1][((high >> 16) & 0xff) as usize]
            ^ CRC_TABLES[0][(high >> 24) as usize];
    }
    for &byte in rest {
        crc = CRC_TABLES[0][((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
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

    /// The byte-at-a-time CRC the slicing-by-8 loop replaced: the oracle.
    fn crc32_bytewise(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc = CRC_TABLES[0][((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
        }
        !crc
    }

    /// Every length around the 8-byte step, at every start offset, and a long
    /// pseudo-random buffer: the slicing loop and its tail agree with the
    /// bytewise CRC.
    #[test]
    fn slicing_crc32_agrees_with_the_bytewise_crc() {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let soup: Vec<u8> = (0..100_003)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect();
        for len in 0..=40 {
            for offset in 0..8 {
                let data = &soup[offset..offset + len];
                assert_eq!(
                    crc32(data),
                    crc32_bytewise(data),
                    "len {len} offset {offset}"
                );
            }
        }
        assert_eq!(crc32(&soup), crc32_bytewise(&soup));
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

    /// Micro-bench of `gzip` and `crc32` on the axum example spec (about
    /// 200 KiB): timings, not a check.
    /// `cargo test -p vespera_core --release --lib gzip_micro_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "micro-benchmark: run explicitly with --release --ignored --nocapture"]
    fn gzip_micro_bench() {
        fn time(iters: u32, mut f: impl FnMut() -> usize) -> f64 {
            let mut best = f64::MAX;
            for _ in 0..7 {
                let started = std::time::Instant::now();
                for _ in 0..iters {
                    std::hint::black_box(f());
                }
                best = best.min(started.elapsed().as_secs_f64() * 1e6 / f64::from(iters));
            }
            best
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/axum-example/openapi.json"
        );
        let data = std::fs::read(path).unwrap();
        let gz = time(40, || gzip(std::hint::black_box(&data)).len());
        let crc = time(400, || crc32(std::hint::black_box(&data)) as usize);
        println!(
            "input {} B: gzip {gz:.1} us, crc32 {crc:.1} us ({:.1}% of gzip)",
            data.len(),
            crc / gz * 100.0
        );
    }
}
