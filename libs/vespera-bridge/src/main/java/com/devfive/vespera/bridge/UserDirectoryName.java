package com.devfive.vespera.bridge;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;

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

    private UserDirectoryName() {}

    /** The directory component for {@code userName} (a {@code null} name is the blank name). */
    static String of(String userName) {
        String raw = userName == null ? "" : userName;
        String name = raw.trim();
        StringBuilder safe = new StringBuilder(name.length());
        // "." / ".." must never become a path component, and blank names have none.
        boolean usable = false;
        for (int i = 0; i < name.length(); i += Character.charCount(name.codePointAt(i))) {
            char c = name.charAt(i);
            boolean plain = c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9'
                    || c == '.' || c == '_' || c == '-';
            safe.append(plain ? c : '_');
            usable |= c != '.';
        }
        if (usable && raw.contentEquals(safe) && !endsInDigest(raw)) {
            return raw;
        }
        return (usable ? safe : new StringBuilder("user")).append('-').append(digest(raw)).toString();
    }

    /** Whether {@code name} ends in a digest suffix, which only a changed name is allowed to carry. */
    private static boolean endsInDigest(String name) {
        int digits = name.length() - DIGEST_HEX_CHARS;
        if (digits < 1 || name.charAt(digits - 1) != '-') {
            return false;
        }
        for (int i = digits; i < name.length(); i++) {
            char c = name.charAt(i);
            if (!(c >= '0' && c <= '9' || c >= 'a' && c <= 'f')) {
                return false;
            }
        }
        return true;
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
