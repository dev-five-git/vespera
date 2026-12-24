package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;

/**
 * A note that a bundled digest sidecar is stale, left in the cache directory
 * that sidecar names ({@code <lib>.sidecar-stale}).
 *
 * <p>A sidecar without the size / CRC-32 line (an older plugin, a hand-written
 * one) can only be found stale by extracting the library and hashing it. That
 * extraction is never published under the stale digest, so without a note
 * every start would write the whole library out again to learn the same
 * thing. With it, a later start skips the sidecar and takes the path of a JAR
 * that has none: hash the resource, verify the cached copy.
 *
 * <p>The note carries no digest and grants nothing: all it can do is make the
 * loader ignore the sidecar and hash the bundled library itself, the
 * conservative path. It names the size and CRC-32 the JAR records for the
 * library entry, so a rebuilt JAR (another library, or a regenerated sidecar
 * that happens to name the same directory) is judged afresh. It is read only
 * from a directory that passed the private-directory checks, and it is removed
 * with that directory by {@link NativeCacheSweep} once nothing touched it for
 * the unused period.
 */
final class StaleSidecarNote {

    /** Suffix of the note file, after the library file name. */
    static final String SUFFIX = ".sidecar-stale";

    /** Longest note read: a longer file is not one of ours. */
    private static final int MAX_BYTES = 128;

    private StaleSidecarNote() {
    }

    private static String text(NativeDigestSidecar.BundledDigest sidecar) {
        return "size=" + sidecar.size() + " crc32=" + NativeDigestSidecar.crcHex(sidecar.crc()) + "\n";
    }

    /** Whether the JAR entry is known well enough to key a note on it. */
    private static boolean keyed(NativeDigestSidecar.BundledDigest sidecar) {
        return sidecar.size() >= 0 && sidecar.crc() >= 0;
    }

    /**
     * Whether {@code dir} holds a note that {@code sidecar} (the digest that
     * names {@code dir}) is stale for exactly this JAR entry.
     */
    static boolean present(Path dir, String filename, NativeDigestSidecar.BundledDigest sidecar) {
        if (!keyed(sidecar)) {
            return false;
        }
        Path note = dir.resolve(filename.concat(SUFFIX));
        try {
            if (!Files.isRegularFile(note, LinkOption.NOFOLLOW_LINKS) || Files.size(note) > MAX_BYTES) {
                return false;
            }
            return text(sidecar).equals(new String(Files.readAllBytes(note), StandardCharsets.US_ASCII));
        } catch (IOException | RuntimeException unreadable) {
            return false;
        }
    }

    /** Leave the note; best effort (without it the next start extracts once more). */
    static void write(Path dir, String filename, NativeDigestSidecar.BundledDigest sidecar) {
        if (!keyed(sidecar)) {
            return;
        }
        try {
            Files.write(dir.resolve(filename + SUFFIX), text(sidecar).getBytes(StandardCharsets.US_ASCII));
        } catch (IOException | RuntimeException bestEffort) {
            // A read-only or full directory: the library still loads.
        }
    }
}
