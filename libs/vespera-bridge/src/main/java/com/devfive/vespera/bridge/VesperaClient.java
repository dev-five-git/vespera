package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import org.jspecify.annotations.NullMarked;
import org.jspecify.annotations.Nullable;

/**
 * Programmatic, in-process client for the embedded Rust app — call vespera
 * routes from Spring services, scheduled jobs or message listeners without
 * going through HTTP or {@link VesperaProxyController}.
 *
 * <pre>{@code
 * VesperaClient client = VesperaClient.create();          // default app
 * VesperaResponse r = client.get("/users/42")
 *         .header("Accept", "application/json")
 *         .send();
 * r.status(); r.header("content-type"); r.bodyString(); r.validationErrors();
 *
 * client.post("/users").json("{\"name\":\"a\"}").send();
 * client.forApp("admin").get("/dashboard").sendAsync()
 *         .thenAccept(resp -> ...);
 * }</pre>
 *
 * <p>Requests are encoded with the same wire codec the proxy uses
 * ({@link VesperaWireCodec}) and dispatched as follows:
 * <ul>
 *   <li>{@link VesperaRequest#send()} — buffered SYNC
 *       ({@link VesperaBridge#dispatchBytes(byte[])}); on a virtual thread
 *       it is poll-first ({@link ParkingDispatch}): the dispatch is polled
 *       once on the calling thread ({@code AsyncDispatch.dispatchPollFirst0})
 *       and answers inline when the handler does not wait, else the virtual
 *       thread parks on a {@code CompletableFuture} a Tokio worker completes
 *       — the carrier is never pinned across a wait
 *       ({@code -Dvespera.virtualThread.pollFirst=false}: always
 *       {@link VesperaBridge#dispatchAsync} + {@code join()}).</li>
 *   <li>{@link VesperaRequest#sendAsync()} — ASYNC
 *       ({@link VesperaBridge#dispatchAsync}); bounded by
 *       {@code vespera.async.maxInFlight} ({@code 503} beyond it).</li>
 *   <li>an {@link InputStream} body — bidirectional streaming
 *       ({@link VesperaBridge#dispatchFullStreaming}): the request body is
 *       pulled chunk-by-chunk, the response is collected in memory.</li>
 * </ul>
 * The pooled DIRECT path stays a proxy optimisation: its per-thread buffer
 * view must be copied out anyway, so the client does not use it.
 *
 * <p>HTTP error statuses are ordinary responses (including the {@code 503}
 * a shut-down runtime answers); only transport failures throw
 * {@link VesperaClientException}. Instances are immutable and thread-safe;
 * the Spring autoconfiguration exposes one as a bean.
 */
@NullMarked
public final class VesperaClient {

    /** Native dispatch seam; package-private so unit tests can fake the JNI side. */
    interface Transport {
        /** Buffered dispatch of a full wire request; returns the wire response. */
        byte[] dispatch(byte[] wireRequest);

        /** Async dispatch; the future always completes with a wire response. */
        CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest);

        /**
         * Bidirectional streaming dispatch of a body-less wire request header;
         * returns the response wire header (the body went to {@code out}).
         */
        byte[] dispatchStreaming(byte[] wireRequestHeader, InputStream in, OutputStream out)
                throws IOException;

        /**
         * Most response-body bytes a streamed dispatch may write to its
         * {@code out} before the client stops collecting ({@code 0} =
         * unlimited): the bidirectional path streams, so the native
         * buffered-response cap does not apply to it.
         */
        default long bufferedResponseCap() {
            return 0;
        }
    }

    /** The real JNI transport — checks {@link VesperaBridge#isInitialized()} first. */
    static final Transport NATIVE = new Transport() {
        @Override
        public byte[] dispatch(byte[] wireRequest) {
            requireInitialized();
            return ParkingDispatch.dispatchBytes(wireRequest, VesperaDirectBufferPool.currentThreadIsVirtual());
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            requireInitialized();
            // The bridge future that calls the client's future itself (no whenComplete stage).
            return AsyncDispatch.dispatchListening(wireRequest);
        }

        @Override
        public byte[] dispatchStreaming(byte[] wireRequestHeader, InputStream in, OutputStream out)
                throws IOException {
            requireInitialized();
            return VesperaBridge.dispatchFullStreaming(wireRequestHeader, in, out);
        }

        @Override
        public long bufferedResponseCap() {
            return VesperaNativeConfig.bufferedResponseCap();
        }

        private void requireInitialized() {
            if (!VesperaBridge.isInitialized()) {
                throw new VesperaClientException(
                        "vespera native library is not initialized: call VesperaBridge.init(...) "
                                + "or set vespera.bridge.library-name");
            }
        }
    };

    private final Transport transport;
    /** Normalised app name; {@code null} = the default app. */
    private final String appName;

    VesperaClient(Transport transport, @Nullable String appName) {
        this.transport = Objects.requireNonNull(transport, "transport");
        this.appName = clientAppName(appName);
    }

    /**
     * The app name a client / request reports and sends: trimmed, and
     * {@code null} for the default app ({@code null}, blank or
     * {@code "_default"}).
     */
    static @Nullable String clientAppName(@Nullable String appName) {
        String normalized = VesperaWireCodec.normalizedAppName(appName);
        // A literal, not AppNameResolver.DEFAULT_APP: the client must not
        // touch the servlet-typed resolver interface.
        return "_default".equals(normalized) ? null : normalized;
    }

    /** A client for the default app (registered with {@code register_app} / {@code jni_app!}). */
    public static VesperaClient create() {
        return new VesperaClient(NATIVE, null);
    }

    /**
     * A client bound to the named app ({@code register_app_named} /
     * {@code jni_apps!}). {@code null}, blank or {@code "_default"} target
     * the default app. An unknown name is answered {@code 404} by Rust.
     */
    public VesperaClient forApp(@Nullable String appName) {
        return new VesperaClient(transport, appName);
    }

    /** The app this client targets, or {@code null} for the default app. */
    public @Nullable String appName() {
        return appName;
    }

    /** Start a {@code GET} request. */
    public VesperaRequest get(String path) {
        return request("GET", path);
    }

    /** Start a {@code HEAD} request. */
    public VesperaRequest head(String path) {
        return request("HEAD", path);
    }

    /** Start a {@code POST} request. */
    public VesperaRequest post(String path) {
        return request("POST", path);
    }

    /** Start a {@code PUT} request. */
    public VesperaRequest put(String path) {
        return request("PUT", path);
    }

    /** Start a {@code PATCH} request. */
    public VesperaRequest patch(String path) {
        return request("PATCH", path);
    }

    /** Start a {@code DELETE} request. */
    public VesperaRequest delete(String path) {
        return request("DELETE", path);
    }

    /** Start an {@code OPTIONS} request. */
    public VesperaRequest options(String path) {
        return request("OPTIONS", path);
    }

    /**
     * Start a request with an arbitrary method token (case-sensitive, sent
     * as given).
     *
     * @param method HTTP method token, e.g. {@code "GET"}
     * @param path   absolute path starting with {@code /}; may carry an
     *               already-encoded {@code ?query}, which {@link
     *               VesperaRequest#query} parameters are appended to
     */
    public VesperaRequest request(String method, String path) {
        return new VesperaRequest(transport, appName, method, path);
    }

    /**
     * Percent-encode one path segment (UTF-8; everything but the RFC 3986
     * unreserved characters), e.g. {@code "/users/" + encodePathSegment(id)}.
     */
    public static String encodePathSegment(String segment) {
        return percentEncode(Objects.requireNonNull(segment, "segment"));
    }

    /** U+FFFD as UTF-8: the replacement for an unpaired surrogate. */
    private static final byte[] UTF8_REPLACEMENT = {(byte) 0xEF, (byte) 0xBF, (byte) 0xBD};

    /**
     * UTF-8 bytes of {@code s}, an unpaired UTF-16 surrogate encoded as U+FFFD
     * like the wire codec's JSON encoder does for the path and headers.
     * ({@code String.getBytes(UTF_8)} would send {@code '?'} instead, so the
     * same character arrived differently in the path and in the query / body.)
     */
    static byte[] utf8(String s) {
        int n = s.length();
        int i = 0;
        while (i < n && !Character.isSurrogate(s.charAt(i))) {
            i++;
        }
        if (i == n) {
            return s.getBytes(StandardCharsets.UTF_8);
        }
        try {
            java.nio.ByteBuffer out = StandardCharsets.UTF_8.newEncoder()
                    .onMalformedInput(java.nio.charset.CodingErrorAction.REPLACE)
                    .onUnmappableCharacter(java.nio.charset.CodingErrorAction.REPLACE)
                    .replaceWith(UTF8_REPLACEMENT)
                    .encode(java.nio.CharBuffer.wrap(s));
            byte[] bytes = new byte[out.remaining()];
            out.get(bytes);
            return bytes;
        } catch (java.nio.charset.CharacterCodingException impossible) {
            // REPLACE never reports.
            throw new IllegalStateException(impossible);
        }
    }

    /**
     * RFC 3986 percent-encoding of UTF-8 bytes; unreserved characters stay
     * literal. An unpaired surrogate is encoded as U+FFFD ({@code %EF%BF%BD}),
     * as {@link #utf8} does.
     */
    static String percentEncode(String s) {
        int n = s.length();
        int i = unreservedPrefix(s);
        if (i == n) {
            return s;
        }
        StringBuilder sb = new StringBuilder(n + 16).append(s, 0, i);
        encodeTail(sb, s, i);
        return sb.toString();
    }

    /** {@link #percentEncode(String)} appended straight to {@code out} (no intermediate String or bytes). */
    static void percentEncodeTo(StringBuilder out, String s) {
        int i = unreservedPrefix(s);
        out.append(s, 0, i);
        if (i < s.length()) {
            encodeTail(out, s, i);
        }
    }

    private static int unreservedPrefix(String s) {
        int n = s.length();
        int i = 0;
        while (i < n && isUnreserved(s.charAt(i))) {
            i++;
        }
        return i;
    }

    /** Percent-encode {@code s[i..]} as UTF-8 into {@code sb} (the U+FFFD rule of {@link #utf8}). */
    private static void encodeTail(StringBuilder sb, String s, int i) {
        int n = s.length();
        while (i < n) {
            char c = s.charAt(i++);
            if (c < 0x80) {
                if (isUnreserved(c)) {
                    sb.append(c);
                } else {
                    appendPercent(sb, c);
                }
            } else if (c < 0x800) {
                appendPercent(sb, 0xC0 | (c >> 6));
                appendPercent(sb, 0x80 | (c & 0x3F));
            } else if (Character.isHighSurrogate(c) && i < n && Character.isLowSurrogate(s.charAt(i))) {
                int cp = Character.toCodePoint(c, s.charAt(i++));
                appendPercent(sb, 0xF0 | (cp >> 18));
                appendPercent(sb, 0x80 | ((cp >> 12) & 0x3F));
                appendPercent(sb, 0x80 | ((cp >> 6) & 0x3F));
                appendPercent(sb, 0x80 | (cp & 0x3F));
            } else if (Character.isSurrogate(c)) {
                // Unpaired surrogate: U+FFFD, like the wire codec's JSON encoder.
                sb.append("%EF%BF%BD");
            } else {
                appendPercent(sb, 0xE0 | (c >> 12));
                appendPercent(sb, 0x80 | ((c >> 6) & 0x3F));
                appendPercent(sb, 0x80 | (c & 0x3F));
            }
        }
    }

    private static void appendPercent(StringBuilder sb, int b) {
        sb.append('%').append(HEX[(b >> 4) & 0xF]).append(HEX[b & 0xF]);
    }

    /**
     * Exact length of {@link #utf8}{@code (s)} without encoding it: an
     * unpaired surrogate counts as the 3 bytes of U+FFFD.
     */
    static long utf8Length(String s) {
        int n = s.length();
        // A tight counted loop over the ASCII prefix (the whole of a typical JSON body):
        // the general loop below steps its index for a surrogate pair, which keeps the
        // JIT from unrolling it.
        int i = 0;
        while (i < n && s.charAt(i) < 0x80) {
            i++;
        }
        if (i == n) {
            return n;
        }
        long extra = 0;
        for (; i < n; i++) {
            char c = s.charAt(i);
            if (c < 0x80) {
                continue;
            }
            if (c < 0x800) {
                extra += 1;
            } else if (Character.isHighSurrogate(c) && i + 1 < n && Character.isLowSurrogate(s.charAt(i + 1))) {
                extra += 2; // 4 bytes for 2 chars
                i++;
            } else {
                extra += 2; // 3 bytes (a BMP character, or U+FFFD for an unpaired surrogate)
            }
        }
        return n + extra;
    }

    /**
     * Write {@link #utf8}{@code (s)} into {@code dst} from {@code off}; the
     * caller sized it with {@link #utf8Length} ({@code utf8Length}). An
     * all-ASCII string is a bulk copy.
     */
    @SuppressWarnings("deprecation")
    static void writeUtf8(String s, long utf8Length, byte[] dst, int off) {
        int n = s.length();
        if (utf8Length == n) {
            // Every char is ASCII: one byte each (String.getBytes(int, int, byte[], int)
            // copies the low byte of each char, exact for ASCII).
            s.getBytes(0, n, dst, off);
            return;
        }
        int p = off;
        for (int i = 0; i < n; i++) {
            char c = s.charAt(i);
            if (c < 0x80) {
                dst[p++] = (byte) c;
            } else if (c < 0x800) {
                dst[p++] = (byte) (0xC0 | (c >> 6));
                dst[p++] = (byte) (0x80 | (c & 0x3F));
            } else if (Character.isHighSurrogate(c) && i + 1 < n && Character.isLowSurrogate(s.charAt(i + 1))) {
                int cp = Character.toCodePoint(c, s.charAt(++i));
                dst[p++] = (byte) (0xF0 | (cp >> 18));
                dst[p++] = (byte) (0x80 | ((cp >> 12) & 0x3F));
                dst[p++] = (byte) (0x80 | ((cp >> 6) & 0x3F));
                dst[p++] = (byte) (0x80 | (cp & 0x3F));
            } else if (Character.isSurrogate(c)) {
                dst[p++] = UTF8_REPLACEMENT[0];
                dst[p++] = UTF8_REPLACEMENT[1];
                dst[p++] = UTF8_REPLACEMENT[2];
            } else {
                dst[p++] = (byte) (0xE0 | (c >> 12));
                dst[p++] = (byte) (0x80 | ((c >> 6) & 0x3F));
                dst[p++] = (byte) (0x80 | (c & 0x3F));
            }
        }
    }

    /**
     * Whether every char of {@code s} is {@code <= U+00FF}. For a compact
     * (Latin-1) string the JIT folds this scan away entirely ({@code charAt}
     * reads a byte), so it only costs on a string that holds wider chars.
     */
    static boolean allLatin1(String s) {
        if (NativeImage.RUNNING) {
            return WireWords.isLatin1(s, new char[Math.min(s.length(), 512)]);
        }
        int n = s.length();
        int i = 0;
        while (i < n && s.charAt(i) <= 0xFF) {
            i++;
        }
        return i == n;
    }

    private static final java.lang.invoke.VarHandle LONGS = java.lang.invoke.MethodHandles
            .byteArrayViewVarHandle(long[].class, java.nio.ByteOrder.LITTLE_ENDIAN);

    /**
     * Copy the low byte of every char of {@code s} (a string {@link #allLatin1}
     * accepted) into {@code dst} from {@code off}, and report whether they are
     * all ASCII — then the copy is exactly {@code utf8(s)}. A bulk copy and an
     * 8-bytes-at-a-time sign-bit check: far cheaper than a per-char scan.
     */
    @SuppressWarnings("deprecation")
    static boolean copyIfAscii(String s, byte[] dst, int off) {
        int n = s.length();
        s.getBytes(0, n, dst, off);
        int end = off + n;
        int i = off;
        long bits = 0;
        for (; i + 8 <= end; i += 8) {
            bits |= (long) LONGS.get(dst, i);
        }
        for (; i < end; i++) {
            bits |= dst[i];
        }
        return (bits & HIGH_BITS) == 0;
    }

    /** The sign bit of each of the eight bytes of a {@code long}. */
    private static final long HIGH_BITS = 0x8080808080808080L;

    /**
     * {@code wire} is a frame whose body, {@code wire[off..]}, is what
     * {@link #copyIfAscii} left for a string that is Latin-1 but not ASCII: one
     * byte per char. Returns the frame with that body as UTF-8 (each byte
     * {@code >= 0x80} becomes two), the prefix and header copied as they are:
     * the header is not serialised a second time and the text is not scanned
     * char by char (the bytes are counted and copied eight at a time).
     *
     * @throws IllegalArgumentException when the UTF-8 body or the frame exceeds 2 GiB
     */
    static byte[] latin1BodyToUtf8(byte[] wire, int off) {
        int end = wire.length;
        long high = 0;
        int i = off;
        for (; i + 8 <= end; i += 8) {
            high += Long.bitCount((long) LONGS.get(wire, i) & HIGH_BITS);
        }
        for (; i < end; i++) {
            high += wire[i] >>> 31; // 1 for a negative byte
        }
        long bodyLength = end - off + high;
        if (bodyLength > VesperaWireCodec.MAX_WIRE_LENGTH) {
            throw new IllegalArgumentException("request body of " + bodyLength
                    + " UTF-8 bytes exceeds 2 GiB; use a streamed (InputStream) body for payloads this large");
        }
        byte[] out = new byte[VesperaWireCodec.wireTotalLength(off - 4, (int) bodyLength)];
        System.arraycopy(wire, 0, out, 0, off);
        int p = off;
        i = off;
        while (i < end) {
            if (i + 8 <= end) {
                long word = (long) LONGS.get(wire, i);
                if ((word & HIGH_BITS) == 0) {
                    // Eight ASCII bytes: at least eight output bytes remain for them.
                    LONGS.set(out, p, word);
                    i += 8;
                    p += 8;
                    continue;
                }
            }
            byte b = wire[i++];
            if (b >= 0) {
                out[p++] = b;
            } else {
                out[p++] = (byte) (0xC0 | (b & 0xFF) >>> 6);
                out[p++] = (byte) (0x80 | b & 0x3F);
            }
        }
        return out;
    }

    private static final char[] HEX = "0123456789ABCDEF".toCharArray();

    private static boolean isUnreserved(char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')
                || c == '-' || c == '.' || c == '_' || c == '~';
    }

    @Override
    public String toString() {
        return "VesperaClient{app=" + (appName == null ? "_default" : appName) + '}';
    }
}
