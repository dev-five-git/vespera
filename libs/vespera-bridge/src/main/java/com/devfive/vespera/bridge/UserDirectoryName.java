package com.devfive.vespera.bridge;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;
import java.util.regex.Pattern;

/**
 * File-name-safe per-user component of the native extraction base
 * ({@code <java.io.tmpdir>/vespera-<component>}).
 *
 * <p>A user name that is already a plain {@code [A-Za-z0-9._-]} token keeps
 * its name, unless it already ends in {@code -<8 hex>}: such a name could equal
 * the digested form of another name ({@code "john_smith-32ddaf65"} is what
 * {@code "john smith"} becomes), so it gets a suffix too. Any other name
 * (characters outside that set, surrounding blanks, blank, or dots-only) is
 * sanitized and gets a {@code -<8 hex>} suffix: the first bytes of the SHA-256
 * of the raw name. Without the suffix two accounts whose sanitized forms
 * collide ({@code "john smith"} and {@code "john_smith"}, or two different
 * non-ASCII names) would share one directory, and the second one would fail
 * the ownership check on every start.
 */
final class UserDirectoryName {

    /** Hex characters of the SHA-256 digest appended to a changed name. */
    private static final int DIGEST_HEX_CHARS = 8;

    /** A name ending in a digest suffix, which only a changed name is allowed to carry. */
    private static final Pattern DIGEST_SUFFIXED = Pattern.compile(".*-[0-9a-f]{8}");

    private UserDirectoryName() {}

    /** The directory component for {@code userName} (a {@code null} name is the blank name). */
    static String of(String userName) {
        String raw = userName == null ? "" : userName;
        String safe = raw.trim().replaceAll("[^A-Za-z0-9._-]", "_");
        // "." / ".." must never become a path component, and blank names have none.
        boolean usable = !safe.isEmpty() && safe.chars().anyMatch(c -> c != '.');
        if (usable && safe.equals(raw) && !DIGEST_SUFFIXED.matcher(raw).matches()) {
            return safe;
        }
        return (usable ? safe : "user") + "-" + digest(raw);
    }

    private static String digest(String raw) {
        try {
            byte[] hash = MessageDigest.getInstance("SHA-256")
                    .digest(raw.getBytes(StandardCharsets.UTF_8));
            return HexFormat.of().formatHex(hash, 0, DIGEST_HEX_CHARS / 2);
        } catch (NoSuchAlgorithmException impossible) {
            throw new IllegalStateException("every JVM provides SHA-256", impossible);
        }
    }
}
