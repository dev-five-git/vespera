package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.Charset;
import java.nio.charset.CharsetEncoder;
import java.nio.charset.CoderResult;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import org.jspecify.annotations.NullMarked;
import org.jspecify.annotations.Nullable;

import com.devfive.vespera.bridge.VesperaBridge.DecodedResponse;

/**
 * Request builder returned by {@link VesperaClient}'s {@code get}/{@code post}/...
 * methods; finish it with {@link #send()} or {@link #sendAsync()}.
 *
 * <p>Header names are lower-cased; {@link #header} replaces a value,
 * {@link #addHeader} joins repeated values with {@code ", "}
 * ({@code "; "} for {@code cookie}) — the wire carries one value per name,
 * like the proxy. Query parameters are percent-encoded (UTF-8, RFC 3986;
 * a space becomes {@code %20}).
 *
 * <p>Header values use the wire's Latin-1 mapping, like a servlet container:
 * a value whose characters are all {@code <= U+00FF} travels as one byte per
 * character, so {@code "café"} reaches Rust as the single byte
 * {@code 0xE9} (not UTF-8; {@code HeaderValue::to_str()} rejects it), while a
 * value with any wider character is sent as UTF-8. Percent- or RFC 8187-encode
 * non-ASCII text for a portable result.
 *
 * <p>The body is raw bytes: {@link #json(String)} sends the string as-is
 * with {@code content-type: application/json} — the bridge never serialises
 * or parses domain JSON. A builder is not thread-safe; a buffered request
 * may be sent repeatedly, an {@link InputStream} body only once.
 */
@NullMarked
public final class VesperaRequest {

    private final VesperaClient.Transport transport;
    private final String method;
    private final String path;
    /** The encoded query, made by the first query part (most requests carry none); {@code null} = none. */
    private @Nullable StringBuilder query;
    /**
     * Headers in insertion order (lower-case names, one joined value each):
     * two parallel arrays, allocated on the first header, instead of a
     * {@code LinkedHashMap} with an entry object per header. A request
     * carries a handful of headers, so lookups scan them (hash first).
     */
    private String[] headerNames;
    private String[] headerValues;
    private int headerCount;
    private String appName;
    private byte[] body = VesperaWireCodec.EMPTY_BODY;
    /** A text body kept as its {@code String} and UTF-8-encoded straight into the wire, or {@code null}. */
    private String bodyText;
    /** The encode-time view of this request (headers, connection facts, text body), made once. */
    private WireView wireView;
    private InputStream bodyStream;
    private boolean streamConsumed;
    private String remoteAddr;
    private String scheme;
    private VesperaPrincipal principal;

    VesperaRequest(VesperaClient.Transport transport, @Nullable String appName, String method, String path) {
        this.transport = transport;
        this.appName = appName;
        this.method = requireToken(Objects.requireNonNull(method, "method"), "method");
        Objects.requireNonNull(path, "path");
        if (path.isEmpty() || path.charAt(0) != '/') {
            throw new IllegalArgumentException("path must start with '/': " + path);
        }
        if (path.indexOf('#') >= 0) {
            throw new IllegalArgumentException("path must not contain a fragment ('#'): " + path);
        }
        int q = path.indexOf('?');
        if (q >= 0) {
            this.path = path.substring(0, q);
            if (q + 1 < path.length()) {
                query = new StringBuilder(path.length() - q + 15).append(path, q + 1, path.length());
            }
        } else {
            this.path = path;
        }
    }

    // ── Target ───────────────────────────────────────────────────────

    /**
     * Route this request to the named app instead of the client's
     * ({@code null} / blank / {@code "_default"} = the default app).
     */
    public VesperaRequest app(@Nullable String appName) {
        this.appName = VesperaClient.clientAppName(appName);
        return this;
    }

    /**
     * Append the query parameter {@code name=value}, both percent-encoded.
     * A {@code null} value appends the bare {@code name}; other values use
     * {@link String#valueOf(Object)}. Repeat the call for repeated keys.
     */
    public VesperaRequest query(String name, @Nullable Object value) {
        Objects.requireNonNull(name, "name");
        StringBuilder q = nextQueryPart();
        VesperaClient.percentEncodeTo(q, name);
        if (value != null) {
            VesperaClient.percentEncodeTo(q.append('='), String.valueOf(value));
        }
        return this;
    }

    /** Append every entry of {@code params} as {@link #query(String, Object)}. */
    public VesperaRequest query(Map<String, ?> params) {
        Objects.requireNonNull(params, "params").forEach(this::query);
        return this;
    }

    /**
     * Append an already-encoded query fragment verbatim (e.g. {@code "a=1&b=2"}).
     *
     * @throws IllegalArgumentException when it contains {@code '#'} (send it as {@code %23})
     */
    public VesperaRequest rawQuery(String encodedQuery) {
        Objects.requireNonNull(encodedQuery, "encodedQuery");
        if (encodedQuery.indexOf('#') >= 0) {
            // The URI parser would cut the query at '#' (a fragment) and drop the rest.
            throw new IllegalArgumentException("query must not contain a fragment ('#'): " + encodedQuery);
        }
        if (!encodedQuery.isEmpty()) {
            nextQueryPart().append(encodedQuery);
        }
        return this;
    }

    /** The query builder, ready for one more part: created on the first, {@code '&'} appended after an earlier one. */
    private StringBuilder nextQueryPart() {
        StringBuilder q = query;
        if (q == null) {
            // Room for a few parameters: the default 16 chars regrow on the second one.
            q = new StringBuilder(64);
            query = q;
        } else if (q.length() > 0) {
            q.append('&');
        }
        return q;
    }

    // ── Headers ──────────────────────────────────────────────────────

    /**
     * Set header {@code name} (case-insensitive) to {@code value}, replacing any
     * previous value. Non-ASCII values follow the Latin-1 mapping (class docs).
     */
    public VesperaRequest header(String name, String value) {
        putHeader(headerName(name), checkHeaderValue(value));
        return this;
    }

    private int headerIndex(String lowerName) {
        int hash = lowerName.hashCode();
        for (int i = 0; i < headerCount; i++) {
            String n = headerNames[i];
            if (n.hashCode() == hash && n.equals(lowerName)) {
                return i;
            }
        }
        return -1;
    }

    /** Replace the value of {@code lowerName} in place, or append it (LinkedHashMap.put order). */
    private void putHeader(String lowerName, String value) {
        int i = headerIndex(lowerName);
        if (i >= 0) {
            headerValues[i] = value;
            return;
        }
        if (headerNames == null) {
            headerNames = new String[8];
            headerValues = new String[8];
        } else if (headerCount == headerNames.length) {
            headerNames = java.util.Arrays.copyOf(headerNames, headerCount * 2);
            headerValues = java.util.Arrays.copyOf(headerValues, headerCount * 2);
        }
        headerNames[headerCount] = lowerName;
        headerValues[headerCount] = value;
        headerCount++;
    }

    /**
     * Add a value to header {@code name}, joining with {@code ", "} ({@code "; "}
     * for cookie). Non-ASCII values follow the Latin-1 mapping (class docs).
     */
    public VesperaRequest addHeader(String name, String value) {
        String key = headerName(name);
        String v = checkHeaderValue(value);
        int i = headerIndex(key);
        if (i >= 0) {
            headerValues[i] = headerValues[i] + (key.equals("cookie") ? "; " : ", ") + v;
        } else {
            putHeader(key, v);
        }
        return this;
    }

    /** {@link #header(String, String)} for every entry. */
    public VesperaRequest headers(Map<String, String> headers) {
        Objects.requireNonNull(headers, "headers").forEach(this::header);
        return this;
    }

    /** Remove header {@code name}. */
    public VesperaRequest removeHeader(String name) {
        int i = headerIndex(headerName(name));
        if (i >= 0) {
            int tail = headerCount - i - 1;
            System.arraycopy(headerNames, i + 1, headerNames, i, tail);
            System.arraycopy(headerValues, i + 1, headerValues, i, tail);
            headerCount--;
            headerNames[headerCount] = null;
            headerValues[headerCount] = null;
        }
        return this;
    }

    /**
     * Client socket address forwarded as the {@code remote_addr} wire field
     * ({@code ConnectInfo<SocketAddr>} in Rust): {@code ip:port}, IPv6 as
     * {@code [ip]:port}. Unparseable values are ignored by Rust.
     */
    public VesperaRequest remoteAddr(@Nullable String remoteAddr) {
        this.remoteAddr = remoteAddr;
        return this;
    }

    /** {@code http} / {@code https}, forwarded as the {@code scheme} wire field. */
    public VesperaRequest scheme(@Nullable String scheme) {
        this.scheme = scheme;
        return this;
    }

    /**
     * Trusted principal forwarded as the {@code principal} wire field (Rust
     * extracts {@code vespera::inprocess::Principal}); {@code null} = anonymous.
     */
    public VesperaRequest principal(@Nullable VesperaPrincipal principal) {
        this.principal = principal;
        return this;
    }

    // ── Body ─────────────────────────────────────────────────────────

    /** Raw JSON text (sent as UTF-8, not parsed) with {@code content-type: application/json}. */
    public VesperaRequest json(String json) {
        return bodyText(Objects.requireNonNull(json, "json"), "application/json");
    }

    /**
     * A UTF-8 text body ({@link VesperaClient#utf8} rules: an unpaired surrogate
     * becomes U+FFFD), kept as the {@code String} and encoded straight into
     * the wire request at send time: no body-sized {@code byte[]} first.
     */
    private VesperaRequest bodyText(String text, @Nullable String contentType) {
        // Header first, as in body(byte[], ...): a rejected content type keeps the old body.
        if (contentType != null) {
            header("content-type", contentType);
        }
        this.body = VesperaWireCodec.EMPTY_BODY;
        this.bodyText = text;
        this.bodyStream = null;
        return this;
    }

    /** Raw JSON bytes (not parsed) with {@code content-type: application/json}. */
    public VesperaRequest json(byte[] json) {
        return body(json, "application/json");
    }

    /** UTF-8 text with {@code content-type: text/plain; charset=utf-8}. */
    public VesperaRequest text(String text) {
        // The charset is known: no content-type parse, no charset lookup.
        return bodyText(Objects.requireNonNull(text, "text"), "text/plain; charset=utf-8");
    }

    /**
     * {@code application/x-www-form-urlencoded} body from {@code fields}
     * (percent-encoded UTF-8; a {@code null} value sends the bare name).
     */
    public VesperaRequest form(Map<String, ?> fields) {
        StringBuilder sb = new StringBuilder();
        Objects.requireNonNull(fields, "fields").forEach((name, value) -> {
            if (sb.length() > 0) {
                sb.append('&');
            }
            VesperaClient.percentEncodeTo(sb, Objects.requireNonNull(name, "field name"));
            if (value != null) {
                VesperaClient.percentEncodeTo(sb.append('='), String.valueOf(value));
            }
        });
        // Percent-encoded, so ASCII: its UTF-8 encoding is the US-ASCII bytes sent before.
        return bodyText(sb.toString(), "application/x-www-form-urlencoded");
    }

    /**
     * Text body encoded with the {@code charset} parameter of
     * {@code contentType} (UTF-8 when absent). For a charset other than UTF-8
     * the encoding is strict: a character the charset cannot represent is
     * never replaced by a substitute byte such as {@code '?'}; the call fails
     * instead, so the server never receives data the caller did not write
     * (UTF-8 keeps the client's U+FFFD rule for unpaired surrogates).
     *
     * @param contentType sent as {@code content-type}; {@code null} leaves the header alone
     * @throws IllegalArgumentException when the {@code charset} parameter names a charset this JVM
     *     does not know or cannot encode (the bytes would not match the declared label), or when
     *     the text has a character the charset cannot encode (the message names it and its index)
     */
    public VesperaRequest body(String text, @Nullable String contentType) {
        Objects.requireNonNull(text, "text");
        if (VesperaResponse.declaresUtf8OrNoCharset(contentType)) {
            // No charset parameter, or "utf-8" itself: nothing to look up (no substring either).
            return bodyText(text, contentType);
        }
        String declared = VesperaResponse.charsetParameter(contentType);
        java.nio.charset.Charset charset = StandardCharsets.UTF_8;
        if (declared != null) {
            try {
                charset = java.nio.charset.Charset.forName(declared);
            } catch (java.nio.charset.IllegalCharsetNameException
                    | java.nio.charset.UnsupportedCharsetException unknown) {
                throw new IllegalArgumentException("the charset '" + declared + "' of content type '"
                        + contentType + "' is not known to this JVM", unknown);
            }
        }
        if (!charset.canEncode()) {
            throw new IllegalArgumentException("the charset " + charset.name() + " of content type '"
                    + contentType + "' can only decode; send the body as bytes or use another charset");
        }
        // UTF-8 keeps the client's documented rule (an unpaired surrogate becomes
        // U+FFFD, see VesperaClient#utf8); every other charset fails on what it cannot encode.
        if (charset.equals(StandardCharsets.UTF_8)) {
            return bodyText(text, contentType);
        }
        return body(encodeStrict(charset, text), contentType);
    }

    /**
     * Encodes {@code text} with a non-UTF-8 {@code charset}, reporting (not
     * substituting) the first character it cannot represent: {@link String#getBytes}
     * would write a {@code '?'} byte for it.
     */
    private static byte[] encodeStrict(Charset charset, String text) {
        CharsetEncoder encoder = charset.newEncoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT);
        CharBuffer in = CharBuffer.wrap(text);
        ByteBuffer out = ByteBuffer.allocate((int) Math.ceil(text.length() * (double) encoder.maxBytesPerChar()));
        CoderResult result = encoder.encode(in, out, true);
        if (result.isError()) {
            // A lone surrogate is malformed input, not a character the charset lacks.
            String reason = result.isMalformed()
                    ? "is not a valid UTF-16 character"
                    : "the charset " + charset.name() + " cannot encode it";
            throw new IllegalArgumentException(String.format(
                    "the text has U+%04X at index %d, which %s",
                    text.codePointAt(in.position()), in.position(), reason));
        }
        encoder.flush(out);
        out.flip();
        byte[] bytes = new byte[out.remaining()];
        out.get(bytes);
        return bytes;
    }

    /**
     * Raw body bytes (used as-is, not copied).
     *
     * @param contentType sent as {@code content-type}; {@code null} leaves the header alone
     */
    public VesperaRequest body(byte[] bytes, @Nullable String contentType) {
        Objects.requireNonNull(bytes, "bytes");
        // The header first: a rejected content type (control characters) throws
        // before the body changes, so a caller that catches it keeps its old body.
        if (contentType != null) {
            header("content-type", contentType);
        }
        this.body = bytes;
        this.bodyText = null;
        this.bodyStream = null;
        return this;
    }

    /**
     * Streamed request body: pulled chunk-by-chunk by Rust through the
     * bidirectional streaming path (no full copy in memory; capped by
     * {@code vespera.limits.maxStreamingRequestBytes}). The response is
     * still collected in memory, up to the buffered-response cap
     * ({@code vespera.limits.maxBufferedResponseBytes}, 256 MiB unless
     * configured; a larger or endless response fails the send with a
     * {@link VesperaClientException} after the handler ran). The native side
     * closes the stream once the dispatch is done with it (after the response
     * drained) when the handler read from it; a read still blocked in it then
     * fails with that close, which does not fail the send. A stream the
     * handler never read (a request answered up front, e.g. {@code 401}) is
     * left open and untouched: closing it stays with the caller, and the
     * request may be sent again. Otherwise callers should not rely on the
     * stream staying open, and it can be sent once; {@link #sendAsync()} needs an
     * {@link Executor} ({@link #sendAsync(Executor)}) because the call blocks.
     *
     * @param contentType sent as {@code content-type}; {@code null} leaves the header alone
     */
    public VesperaRequest body(InputStream stream, @Nullable String contentType) {
        Objects.requireNonNull(stream, "stream");
        // Header first, as in body(byte[], ...): a rejected content type leaves
        // the previous body in place.
        if (contentType != null) {
            header("content-type", contentType);
        }
        this.bodyStream = stream;
        this.streamConsumed = false;
        this.body = VesperaWireCodec.EMPTY_BODY;
        this.bodyText = null;
        return this;
    }

    // ── Send ─────────────────────────────────────────────────────────

    /**
     * Dispatch synchronously (SYNC; parks instead of pinning on a virtual
     * thread) and return the response — any HTTP status included.
     *
     * @throws VesperaClientException on a transport failure (library not
     *         initialised, malformed wire response, streamed body failure)
     * @throws IllegalArgumentException when the encoded request cannot be
     *         buffered: a wire past 2 GiB, or a header block past 64 MiB (the
     *         cases {@link #sendAsync()} completes its future with)
     */
    public VesperaResponse send() {
        if (bodyStream != null) {
            return sendStreaming();
        }
        byte[] wire = encodeBuffered();
        byte[] response;
        try {
            response = transport.dispatch(wire);
        } catch (UnsatisfiedLinkError e) {
            throw nativeMissing(e);
        }
        return decode(response);
    }

    /**
     * Dispatch asynchronously (ASYNC, {@link VesperaBridge#dispatchAsync}).
     * The future completes on a Rust Tokio worker thread — attach blocking
     * or heavy continuations with the {@code *Async} variants, and never call
     * a blocking vespera dispatch ({@link #send()}) inline from one; or use
     * {@link #sendAsync(Executor)}. Transport failures complete the future
     * exceptionally with {@link VesperaClientException}. A request that cannot
     * be encoded (for example a header block past the 64 MiB ceiling) completes
     * it the same way, with an {@link IllegalArgumentException}. Cancelling the
     * returned future (or completing it exceptionally, e.g. via
     * {@code orTimeout}) cancels the native dispatch: the Rust handler is
     * dropped and its in-flight slot released.
     *
     * @throws IllegalStateException for an {@link InputStream} body (use
     *         {@link #sendAsync(Executor)})
     */
    public CompletableFuture<VesperaResponse> sendAsync() {
        if (bodyStream != null) {
            throw new IllegalStateException(
                    "a streamed (InputStream) body blocks while it is read; use sendAsync(Executor)");
        }
        return new ClientAsyncSend(dispatchAsync(), null).start();
    }

    /**
     * {@link #sendAsync()} with the response decoded — and dependent stages
     * run — on {@code executor} instead of the Tokio worker. An
     * {@link InputStream} body runs the blocking {@link #send()} on it.
     * When {@code executor} rejects the decode (a saturated bounded pool), the
     * handler already ran, so the response is not dropped: the decode and the
     * dependent stages run on {@link CompletableFuture#defaultExecutor()} (the
     * common pool) instead, and on the completing Tokio worker only if that
     * refuses the task as well. The decode itself reads the wire header only
     * (no body copy), so it never holds a worker for long; a dependent stage
     * can. An executor that runs tasks on the submitting thread (a
     * {@code CallerRunsPolicy} pool under saturation) runs them on the worker.
     */
    public CompletableFuture<VesperaResponse> sendAsync(Executor executor) {
        Objects.requireNonNull(executor, "executor");
        if (bodyStream != null) {
            // The blocking send is its own source: cancelling the caller's future
            // cancels this task (not interrupted; a queued one never runs).
            CompletableFuture<VesperaResponse> task = CompletableFuture.supplyAsync(this::send, executor);
            return ClientAsyncSend.propagateCancellation(task, task);
        }
        return new ClientAsyncSend(dispatchAsync(), executor).start();
    }

    private CompletableFuture<byte[]> dispatchAsync() {
        byte[] wire;
        try {
            wire = encodeBuffered();
        } catch (IllegalArgumentException e) {
            return CompletableFuture.failedFuture(e);
        }
        try {
            return transport.dispatchAsync(wire);
        } catch (VesperaClientException e) {
            return CompletableFuture.failedFuture(e);
        } catch (UnsatisfiedLinkError e) {
            return CompletableFuture.failedFuture(nativeMissing(e));
        }
    }

    private VesperaResponse sendStreaming() {
        if (streamConsumed) {
            throw new IllegalStateException("the InputStream body was already sent");
        }
        // Encode first: a failed encode never touched the body, so it may be sent again.
        byte[] header = encode(VesperaWireCodec.EMPTY_BODY);
        streamConsumed = true;
        ClientStreamedBody.ExposedOutput out =
                new ClientStreamedBody.ExposedOutput(transport.bufferedResponseCap());
        ClientStreamedBody.ReadTracking tracked = new ClientStreamedBody.ReadTracking(bodyStream);
        byte[] responseHeader;
        try {
            responseHeader = transport.dispatchStreaming(header, tracked, out);
        } catch (IOException e) {
            // Same rule as the unchecked branches: a dispatch that failed
            // before the request body was read leaves it sendable again (unless
            // the native side closed it, see releaseUnreadStream).
            releaseUnreadStream(tracked);
            if (out.overflowed) {
                throw responseOverCap(out, e);
            }
            VesperaClientException failure = new VesperaClientException(
                    "streamed response failed "
                            + (out.size() > 0 ? "after body bytes were written"
                                    : "before any body byte was written"),
                    e);
            if (tracked.readFailure != null && tracked.readFailure != e) {
                failure.addSuppressed(tracked.readFailure);
            }
            throw failure;
        } catch (UnsatisfiedLinkError e) {
            releaseUnreadStream(tracked);
            throw nativeMissing(e);
        } catch (RuntimeException e) {
            // e.g. "native library is not initialized": thrown before the
            // body was touched, so the same request may be sent again.
            releaseUnreadStream(tracked);
            if (out.overflowed) {
                throw responseOverCap(out, e);
            }
            throw e;
        }
        // A response that came back without the handler reading the body
        // (a 401 / 404 answered up front) leaves the stream untouched and open:
        // it may be sent again, and closing it stays with the caller.
        releaseUnreadStream(tracked);
        if (out.overflowed) {
            // The refused write was the first one: the native side returned
            // the header without a body instead of aborting.
            throw responseOverCap(out, null);
        }
        Exception readFailure = tracked.readFailure;
        if (readFailure != null) {
            // The native side turned it into a request-body error and the
            // handler answered something (400 / 500 / even 200): the response
            // does not describe the request the caller meant to send.
            throw new VesperaClientException("reading the request body InputStream failed", readFailure);
        }
        VesperaResponse head = decode(responseHeader);
        if (out.size() == 0) {
            // Nothing streamed: an empty body, or an error wire carrying its own small body.
            return head;
        }
        DecodedResponse d = head.decoded();
        // The growth buffer can be up to twice the body: the response would
        // retain that for its lifetime.
        out.trimIfWasteful();
        // `out` is local and complete (the native call returned), so its array
        // backs this response alone.
        return new VesperaResponse(new DecodedResponse(
                d.status(), d.headers(), d.metadata(), out.view(), d.validationErrors()),
                out.array(), 0);
    }

    /** Encode this request (with {@code payload} as body) via the shared wire codec. */
    byte[] encode(byte[] payload) {
        return VesperaWireCodec.encodeRequest(appName, method, path, queryOrNull(), wireView(), payload);
    }

    /** Encode the buffered request: its byte body, or its text body UTF-8-encoded straight into the wire. */
    byte[] encodeBuffered() {
        String text = bodyText;
        if (text == null) {
            return encode(body);
        }
        WireView view = wireView();
        if (VesperaClient.allLatin1(text)) {
            // Optimistic ASCII (a typical JSON body): its UTF-8 length is its length, and
            // the body is a bulk copy verified afterwards, with no per-char length scan.
            view.textLength = -1;
            byte[] wire = VesperaWireCodec.encodeRequest(
                    appName, method, path, queryOrNull(), view, text.length(), view);
            // Latin-1 but not ASCII: the header just built and the bytes just copied are
            // reused (no second header, no char-by-char pass over the text).
            return view.asciiVerified ? wire : VesperaClient.latin1BodyToUtf8(wire, wire.length - text.length());
        }
        long length = VesperaClient.utf8Length(text);
        if (length > VesperaWireCodec.MAX_WIRE_LENGTH) {
            // The wire length check would reject it anyway; never truncate the int.
            throw new IllegalArgumentException("request body of " + length
                    + " UTF-8 bytes exceeds 2 GiB; use a streamed (InputStream) body for payloads this large");
        }
        view.textLength = length;
        return VesperaWireCodec.encodeRequest(appName, method, path, queryOrNull(), view, (int) length, view);
    }

    private @Nullable CharSequence queryOrNull() {
        // The codec escapes the builder's chars directly: no copy per encode.
        StringBuilder q = query;
        return q == null || q.length() == 0 ? null : q;
    }

    private WireView wireView() {
        WireView view = wireView;
        if (view == null) {
            view = new WireView();
            wireView = view;
        }
        return view;
    }

    /**
     * This request as the codec reads it at encode time — headers, connection
     * facts, and the text body writer — made once per request (an encode is
     * synchronous and a builder is not thread-safe, so reading the live fields
     * is the snapshot the old per-encode copy took).
     */
    private final class WireView implements VesperaBridge.HeaderSource, VesperaWireCodec.BodyWriter {
        /**
         * {@link VesperaClient#utf8Length} of {@link #bodyText}, set by {@link #encodeBuffered};
         * {@code -1} = an optimistic all-ASCII write, verified into {@link #asciiVerified}.
         */
        long textLength;
        /** Whether the optimistic write found only ASCII (the wire is then exact). */
        boolean asciiVerified;

        @Override
        public void writeTo(VesperaBridge.HeaderSink sink) {
            for (int i = 0; i < headerCount; i++) {
                sink.put(headerNames[i], headerValues[i]);
            }
        }

        @Override
        public void writeTo(byte[] wire, int offset) {
            String text = bodyText;
            if (textLength < 0) {
                asciiVerified = VesperaClient.copyIfAscii(text, wire, offset);
                return;
            }
            VesperaClient.writeUtf8(text, textLength, wire, offset);
        }

        @Override
        public String remoteAddr() {
            return remoteAddr;
        }

        @Override
        public String scheme() {
            return scheme;
        }

        @Override
        public VesperaPrincipal principal() {
            return principal;
        }
    }

    static VesperaResponse decode(byte[] wire) {
        if (wire == null) {
            throw new VesperaClientException("native dispatch returned no wire response");
        }
        try {
            // The body view is the tail of `wire` (a fresh native result nothing
            // else holds), so bodyString() can decode it in place.
            DecodedResponse decoded = VesperaWireCodec.decodeResponse(wire);
            return new VesperaResponse(decoded, wire, wire.length - decoded.body().remaining());
        } catch (RuntimeException e) {
            throw new VesperaClientException("malformed wire response (" + wire.length + " bytes)", e);
        }
    }

    private static VesperaClientException responseOverCap(
            ClientStreamedBody.ExposedOutput out, @Nullable Throwable cause) {
        return new VesperaClientException("the response to a streamed (InputStream) request is collected in"
                + " memory and exceeded the buffered-response cap of " + out.limit()
                + " bytes (vespera.limits.maxBufferedResponseBytes); the handler ran", cause);
    }

    /**
     * A failed send that never read the body leaves the stream sendable again.
     * A stream the native side closed during the dispatch is NOT re-armed,
     * even one nothing read: {@link ClientStreamedBody.ReadTracking#close()} counts as a use. The
     * dispatch took the stream and closed it when it finished, so a resend
     * would read a stream the native side has already released.
     */
    private void releaseUnreadStream(ClientStreamedBody.ReadTracking tracked) {
        if (!tracked.touched) {
            streamConsumed = false;
        }
    }

    private static VesperaClientException nativeMissing(UnsatisfiedLinkError e) {
        return new VesperaClientException(
                "vespera native dispatch symbol is unavailable (library not loaded or "
                        + "from another release): " + e.getMessage(), e);
    }

    // ── Validation ───────────────────────────────────────────────────

    private static String headerName(String name) {
        return requireToken(Objects.requireNonNull(name, "header name"), "header name")
                .toLowerCase(Locale.ROOT);
    }

    private static String checkHeaderValue(String value) {
        Objects.requireNonNull(value, "header value");
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            // RFC 9110 field-value: no control characters except HTAB
            // (CR / LF / NUL split or truncate the header; the others are
            // rejected by servers and proxies alike).
            if ((c < 0x20 && c != '\t') || c == 0x7F) {
                throw new IllegalArgumentException(
                        "header value must not contain control characters (except HTAB): 0x"
                                + Integer.toHexString(c));
            }
        }
        return value;
    }

    /** RFC 9110 token ({@code tchar}+), used for method and header names. */
    private static String requireToken(String s, String what) {
        if (s.isEmpty()) {
            throw new IllegalArgumentException(what + " must not be empty");
        }
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            boolean tchar = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')
                    || "!#$%&'*+-.^_`|~".indexOf(c) >= 0;
            if (!tchar) {
                throw new IllegalArgumentException(what + " is not a valid HTTP token: " + s);
            }
        }
        return s;
    }

    // ── Accessors (diagnostics / tests) ──────────────────────────────

    /** HTTP method. */
    public String method() {
        return method;
    }

    /** Path without the query. */
    public String path() {
        return path;
    }

    /** Encoded query string ({@code ""} when none). */
    public String queryString() {
        return query == null ? "" : query.toString();
    }

    /** Target app name, or {@code null} for the default app. */
    public @Nullable String appName() {
        return appName;
    }

    /** Current header value for {@code name}, or {@code null}. */
    public @Nullable String headerValue(String name) {
        int i = headerIndex(Objects.requireNonNull(name, "name").toLowerCase(Locale.ROOT));
        return i < 0 ? null : headerValues[i];
    }
}
