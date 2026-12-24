package com.devfive.vespera.bridge;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Random;
import java.util.Set;

/**
 * The generated half of the servlet proxy oracle ({@link ServletProxyOracle}):
 * random raw HTTP/1.x requests, the answer a Rust handler gives to each, and an
 * independent model of what the proxy must hand to Rust for it. Nothing here
 * calls a class of the proxy: the model is written from the README and the
 * RFCs, so a mistake in the proxy cannot hide in it.
 */
final class ServletProxyCorpus {
    private ServletProxyCorpus() {}

    /** How the request body is framed on the wire. */
    enum Framing { NONE, LENGTH, CHUNKED, LENGTH_AND_CHUNKED }

    /** What a servlet filter in front of the proxy did to the exchange. */
    enum Filter { NONE, READS_PARAMETERS, WRAPS_REQUEST, WRAPS_RESPONSE, SETS_HEADERS }

    /** How the native call ends instead of answering normally. */
    enum Failure {
        NONE,
        /** It throws (ASYNC: the future fails) before any answer. */
        THROWS,
        /** Its answer is not a wire frame. */
        MALFORMED,
        /** Streaming modes: the body fails, or the handler panics, before anything reached the client. */
        STREAM_ERROR, STREAM_PANIC,
        /** Streaming modes: the body fails after its first bytes were flushed to the client. */
        LATE_STREAM_ERROR
    }

    /** How much of a streamed request body the handler reads. */
    enum Reads { ALL, NOTHING, SOME }

    /** One request and the answer scripted for it. */
    static final class Case {
        int id;
        String method;
        /** Context and servlet path in front of {@link #target}, as the client spells them. */
        String prefix = "";
        /** The raw request target behind {@link #prefix}: path and optional {@code ?query}. */
        String target;
        boolean http10;
        boolean keepAlive = true;
        /** Client headers in sending order (without {@code Host} and the framing headers). */
        final List<String[]> headers = new ArrayList<>();
        byte[] body = new byte[0];
        Framing framing = Framing.NONE;
        int[] chunks = {};
        boolean trailers;
        Filter filter = Filter.NONE;
        Reads reads = Reads.ALL;
        /** Dispatch mode the application's resolver asks for; {@code null}: the built-in resolver decides. */
        DispatchMode forced;

        int status = 200;
        final List<String[]> answerHeaders = new ArrayList<>();
        byte[] answer = new byte[0];
        /** Sizes of the body frames a streamed answer is written in. */
        int[] frames = {};
        Failure failure = Failure.NONE;

        String path() {
            int query = target.indexOf('?');
            return query < 0 ? target : target.substring(0, query);
        }

        String query() {
            int query = target.indexOf('?');
            return query < 0 ? "" : target.substring(query + 1);
        }

        String header(String name) {
            for (String[] header : headers) {
                if (header[0].equalsIgnoreCase(name)) {
                    return header[1];
                }
            }
            return null;
        }

        boolean head() {
            return method.equals("HEAD");
        }

        String describe() {
            StringBuilder out = new StringBuilder("case ").append(id).append(": ").append(method).append(' ')
                    .append(prefix).append(target).append(http10 ? " HTTP/1.0" : " HTTP/1.1").append(" framing=").append(framing)
                    .append(" body=").append(body.length).append(" filter=").append(filter).append(" reads=")
                    .append(reads).append(" forced=").append(forced).append(" failure=").append(failure)
                    .append(" headers=[");
            headers.forEach(h -> out.append(h[0]).append(": ").append(h[1]).append(" | "));
            out.append("] answer=").append(status).append(" bytes=").append(answer.length).append(" [");
            answerHeaders.forEach(h -> out.append(h[0]).append(": ").append(h[1]).append(" | "));
            return out.append(']').toString();
        }
    }

    // ── Generator ───────────────────────────────────────────────────────

    private static final String[] METHODS = {
        "GET", "GET", "GET", "GET", "HEAD", "POST", "POST", "POST", "PUT", "PATCH", "DELETE", "DELETE", "PROPFIND"};
    private static final String[] SEGMENTS = {
        "users", "42", "a%20b", "%E2%82%AC", "caf%C3%A9", "x;v=1", "x;v=1;w=2,3", ";only=param", "~tilde", "a:b", "@me",
        "$x", "(y)", "'q'", "a,b", "*", "100%25", "a+b", "", "..", ".", "%2e", "%2E%2e", "v1.0", "index.html", "a=b", "-", "_"};
    private static final String[] QUERIES = {
        "", "", "", "?", "?a=1", "?a=1&b=%26&c", "?q=%E2%82%AC", "?a=b?c", "?x=//../;y", "?%zz", "?a=1&a=2&=&&",
        "?name=J%C3%A9&name=x", "?plus=a+b"};
    private static final String[][] PLAIN_HEADERS = {
        {"Accept", "application/json, text/plain, */*"}, {"accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8"},
        {"User-Agent", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36"}, {"Referer", "https://example.com/a?b=c"},
        {"Accept-Language", "ko-KR,ko;q=0.9"}, {"Authorization", "Bearer abc.def-ghi_jkl=="}, {"DNT", "1"},
        {"X-Real-IP", "198.51.100.7"}, {"X-Forwarded-For", "198.51.100.7, 10.0.0.1"}, {"X-Requested-With", "XMLHttpRequest"},
        {"x-lower-only", "v"}, {"X-UPPER-ONLY", "V"}, {"X-Amzn-Trace-Id", "Root=1-67891233-abcdef012345678912345678"},
        {"If-None-Match", "\"abc\", W/\"def\""}, {"If-Modified-Since", "Sat, 29 Oct 1994 19:43:31 GMT"},
        {"Range", "bytes=0-99"}, {"X-Empty", ""}, {"X-Quoted", "a \"b, c\" \\ d"}, {"X-Json", "{\"k\":[1,2]}"},
        {"X-Padded", "  inner  value  "}, {"Cache-Control", "no-cache"}, {"Content-Language", "ko"},
        {"Traceparent", "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"}, {"X-Symbols!#$%&'*+.^_`|~", "x"}};

    /**
     * Spellings of {@code /ctx/v1} the container maps to that context and
     * servlet. One of the servlet path itself ({@code /ctx/%761},
     * {@code /ctx//v1}) is not among them: Spring's own path parser refuses it
     * with a {@code 500} before any controller runs.
     */
    static final String[] PREFIXES = {
        "/ctx/v1", "/ctx/v1", "/ctx/v1", "/%63tx/v1", "/ctx;a=b/v1", "/x/../ctx/v1", "/./ctx/v1"};

    static Case generate(Random random, int id, boolean allModes) {
        Case c = new Case();
        c.id = id;
        c.method = pick(random, METHODS);
        StringBuilder target = new StringBuilder();
        int segments = random.nextInt(5);
        int depth = 0;
        for (int i = 0; i < segments; i++) {
            String segment = pick(random, SEGMENTS);
            boolean up = segment.replace("%2e", ".").replace("%2E", ".").equals("..");
            if (up && depth == 0) {
                // Above the root: the container answers 400 itself.
                segment = "up";
                up = false;
            }
            depth += up ? -1 : segment.isEmpty() || segment.equals(".") || segment.equals("%2e")
                    || segment.startsWith(";") ? 0 : 1;
            target.append('/').append(segment);
        }
        if (target.length() == 0) {
            target.append('/');
        }
        c.target = target + pick(random, QUERIES);
        requestHeaders(random, c);
        requestBody(random, c);
        if (random.nextInt(12) == 0 && c.framing != Framing.CHUNKED && c.framing != Framing.LENGTH_AND_CHUNKED) {
            c.http10 = true;
        }
        c.keepAlive = !c.http10 && random.nextInt(10) != 0;
        if (random.nextInt(4) == 0) {
            c.filter = Filter.values()[random.nextInt(Filter.values().length)];
        }
        if (c.filter == Filter.READS_PARAMETERS && (c.target.endsWith("?%zz") || c.target.endsWith("&=&&"))) {
            // The container refuses these when a filter asks for the parameters: 400, no proxy involved.
            c.target = c.path() + "?a=1&b=2";
        }
        c.reads = random.nextInt(4) == 0 ? (random.nextBoolean() ? Reads.NOTHING : Reads.SOME) : Reads.ALL;
        if (allModes) {
            c.forced = DispatchMode.values()[random.nextInt(DispatchMode.values().length)];
        }
        answer(random, c);
        failure(random, c);
        return c;
    }

    private static void failure(Random random, Case c) {
        boolean streamed = streamed(c);
        Failure failure = random.nextInt(14) == 0
                ? Failure.values()[1 + random.nextInt(streamed ? 5 : 2)] : Failure.NONE;
        if (failure == Failure.LATE_STREAM_ERROR
                && (c.head() || c.http10 || c.answer.length < 200 || !statusHasBody(c.status))) {
            // Nothing the client could tell from a complete answer.
            failure = Failure.STREAM_ERROR;
        }
        c.failure = failure;
    }

    static boolean streamed(Case c) {
        DispatchMode mode = expectedMode(c);
        return mode == DispatchMode.STREAMING || mode == DispatchMode.BIDIRECTIONAL_STREAMING;
    }

    static boolean statusHasBody(int status) {
        return status != 204 && status != 205 && status != 304;
    }

    private static void requestHeaders(Random random, Case c) {
        int count = random.nextInt(6) == 0 ? 14 + random.nextInt(14) : random.nextInt(9);
        Set<String> used = new HashSet<>();
        for (int i = 0; i < count; i++) {
            String[] header = PLAIN_HEADERS[random.nextInt(PLAIN_HEADERS.length)];
            if (used.add(header[0].toLowerCase(Locale.ROOT))) {
                c.headers.add(header);
            } else {
                c.headers.add(new String[] {"X-Extra-" + i, "value " + i});
            }
        }
        if (random.nextInt(4) == 0) {
            c.headers.add(new String[] {"Cookie", "a=1; b=\"2,3\""});
            if (random.nextInt(3) == 0) {
                c.headers.add(new String[] {random.nextBoolean() ? "cookie" : "Cookie", "c=4"});
            }
        }
        if (random.nextInt(6) == 0) {
            // One field on several lines, under one or two spellings.
            String second = random.nextBoolean() ? "X-Multi" : "x-MULTI";
            c.headers.add(new String[] {"X-Multi", "one"});
            c.headers.add(random.nextInt(c.headers.size() + 1), new String[] {second, "two, three"});
            if (random.nextBoolean()) {
                c.headers.add(new String[] {"x-multi", ""});
            }
        }
        if (random.nextInt(6) == 0) {
            c.headers.add(new String[] {"X-Latin", "caf\u00e9 \u00ff"});
        }
        if (random.nextInt(8) == 0) {
            c.headers.add(random.nextInt(c.headers.size() + 1), new String[] {"X-Hop", "secret"});
            c.headers.add(random.nextInt(c.headers.size() + 1),
                    new String[] {"Connection", random.nextBoolean() ? "keep-alive, X-Hop" : "x-hop ,, X-Absent"});
            c.headers.add(new String[] {"Keep-Alive", "timeout=5"});
        }
        if (random.nextInt(10) == 0) {
            c.headers.add(new String[] {"TE", "trailers"});
            c.headers.add(new String[] {"Proxy-Authorization", "Basic eDp5"});
        }
        switch (random.nextInt(10)) {
            case 0 -> c.headers.add(new String[] {"X-Request-Id", "client-id-" + c.id});
            case 1 -> c.headers.add(new String[] {"x-request-id", "not valid \u00e9"});
            case 2 -> {
                c.headers.add(new String[] {"X-Request-Id", "first-" + c.id});
                c.headers.add(new String[] {"X-Request-ID", "second-" + c.id});
            }
            default -> { }
        }
        if (random.nextInt(8) == 0) {
            c.headers.add(new String[] {"X-Vespera-App", random.nextInt(4) == 0 ? "hidden" : "admin"});
        }
        if (random.nextInt(8) == 0) {
            c.headers.removeIf(h -> h[0].equalsIgnoreCase("accept"));
            c.headers.add(new String[] {"Accept", pick(random, new String[] {
                "text/event-stream", "application/json, application/x-ndjson;q=0.5", "text/event-stream;q=0",
                "json", "/", "text/html; charset"})});
        }
    }

    private static void requestBody(Random random, Case c) {
        boolean safe = c.method.equals("GET") || c.method.equals("HEAD");
        if (random.nextInt(safe ? 12 : 5) != 0 && safe || !safe && random.nextInt(6) == 0) {
            if (random.nextInt(8) == 0) {
                c.framing = Framing.LENGTH;
            }
            return;
        }
        int kind = random.nextInt(8);
        if (kind == 0) {
            c.headers.add(new String[] {"Content-Type", random.nextBoolean()
                    ? "application/x-www-form-urlencoded" : "application/x-www-form-urlencoded; charset=UTF-8"});
            c.body = pick(random, new String[] {
                "a=1&b=two", "name=J%C3%A9&name=second&empty=", "a=1&a=2&a=3", "x=%26%3D%2B&y=a+b"})
                    .getBytes(StandardCharsets.US_ASCII);
        } else if (kind == 1) {
            c.headers.add(new String[] {"Content-Type", "multipart/form-data; boundary=XbX"});
            c.body = ("--XbX\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.bin\"\r\n"
                    + "Content-Type: application/octet-stream\r\n\r\n" + "0123456789".repeat(random.nextInt(900))
                    + "\r\n--XbX--\r\n").getBytes(StandardCharsets.US_ASCII);
        } else {
            if (kind != 2) {
                c.headers.add(new String[] {"Content-Type", pick(random, new String[] {
                    "application/json", "application/json; charset=utf-8", "text/plain", "application/octet-stream"})});
            }
            c.body = new byte[size(random)];
            random.nextBytes(c.body);
        }
        if (random.nextInt(4) != 0 || c.body.length == 0 && random.nextBoolean()) {
            c.framing = Framing.LENGTH;
            return;
        }
        c.framing = random.nextInt(8) == 0 ? Framing.LENGTH_AND_CHUNKED : Framing.CHUNKED;
        c.chunks = split(random, c.body.length);
        c.trailers = random.nextInt(4) == 0;
    }

    /** Mostly small, often around the 8 KiB buffers of the container, sometimes large. */
    private static int size(Random random) {
        return switch (random.nextInt(12)) {
            case 0 -> 0;
            case 1 -> 8191 + random.nextInt(4);
            case 2 -> 16_000 + random.nextInt(20_000);
            case 3 -> random.nextInt(6) == 0 ? 256 * 1024 + random.nextInt(3) - 1 : 5000;
            default -> 1 + random.nextInt(3000);
        };
    }

    private static int[] split(Random random, int total) {
        List<Integer> parts = new ArrayList<>();
        for (int left = total; left > 0;) {
            int part = Math.min(left, 1 + random.nextInt(random.nextBoolean() ? 100 : 20_000));
            parts.add(part);
            left -= part;
            if (parts.size() > 200) {
                parts.add(left);
                left = 0;
            }
        }
        parts.removeIf(p -> p == 0);
        return parts.stream().mapToInt(Integer::intValue).toArray();
    }

    private static final int[] STATUSES = {
        200, 200, 200, 200, 200, 201, 202, 204, 205, 206, 301, 302, 304, 400, 401, 404, 409, 422, 500, 503};
    private static final String[][] ANSWER_HEADERS = {
        {"vary", "origin"}, {"vary", "accept-encoding"}, {"cache-control", "no-store"}, {"x-content-type-options", "nosniff"},
        {"set-cookie", "s=1; Path=/; HttpOnly"}, {"set-cookie", "t=\"a,b\"; Secure"}, {"etag", "\"v1\""},
        {"last-modified", "Sat, 29 Oct 1994 19:43:31 GMT"}, {"location", "/next?a=1"}, {"content-language", "ko"},
        {"content-disposition", "attachment; filename=\"r\u00e9sum\u00e9.pdf\""}, {"x-empty", ""}, {"link", "</a>; rel=next"},
        {"access-control-allow-origin", "https://rust.example"}, {"access-control-expose-headers", "x-a"},
        {"keep-alive", "timeout=1"}, {"server", "axum"}, {"date", "Sat, 29 Oct 1994 19:43:31 GMT"},
        {"content-encoding", "br"}, {"accept-ranges", "bytes"}, {"content-range", "bytes 0-9/100"}, {"retry-after", "3"}};

    private static void answer(Random random, Case c) {
        c.status = STATUSES[random.nextInt(STATUSES.length)];
        switch (random.nextInt(8)) {
            case 0 -> { }
            case 1 -> c.answerHeaders.add(new String[] {"content-type", "text/plain; charset=utf-8"});
            case 2 -> c.answerHeaders.add(new String[] {"content-type", "text/html; charset=\"iso-8859-1\""});
            case 3 -> c.answerHeaders.add(new String[] {"content-type", "json"});
            default -> c.answerHeaders.add(new String[] {"content-type", "application/json"});
        }
        int count = random.nextInt(6) == 0 ? 12 : random.nextInt(6);
        for (int i = 0; i < count; i++) {
            c.answerHeaders.add(ANSWER_HEADERS[random.nextInt(ANSWER_HEADERS.length)]);
        }
        if (random.nextInt(10) == 0) {
            c.answerHeaders.add(new String[] {"x-hop", "1"});
            c.answerHeaders.add(new String[] {"connection", "close, X-Hop"});
        }
        if (random.nextInt(10) == 0) {
            c.answerHeaders.add(new String[] {"transfer-encoding", "chunked"});
        }
        if (random.nextInt(8) == 0) {
            c.answerHeaders.add(new String[] {"x-request-id", "rust-" + c.id});
        }
        boolean bodyless = c.status == 204 || c.status == 205 || c.status == 304;
        if (!bodyless && !c.head() && random.nextInt(8) != 0) {
            c.answer = new byte[size(random)];
            random.nextBytes(c.answer);
        }
        // axum declares the exact length, and for HEAD the length GET would have had.
        if (random.nextInt(4) != 0) {
            long declared = c.head() ? random.nextInt(5000) : c.answer.length;
            if (!bodyless || random.nextBoolean()) {
                c.answerHeaders.add(new String[] {"content-length", Long.toString(declared)});
            }
        }
        c.frames = split(random, c.answer.length);
        // Rust groups the values of one name (HeaderMap), so does the wire header.
        Map<String, List<String[]>> grouped = new LinkedHashMap<>();
        c.answerHeaders.forEach(h -> grouped.computeIfAbsent(h[0], k -> new ArrayList<>()).add(h));
        c.answerHeaders.clear();
        grouped.values().forEach(c.answerHeaders::addAll);
    }

    static <T> T pick(Random random, T[] from) {
        return from[random.nextInt(from.length)];
    }

    // ── Rendering ───────────────────────────────────────────────────────

    /** The raw request; {@code side} ("prx" / "ref") selects who answers it. */
    static byte[] render(Case c, String side) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        StringBuilder head = new StringBuilder(c.method).append(' ').append(c.prefix).append(c.target)
                .append(c.http10 ? " HTTP/1.0\r\n" : " HTTP/1.1\r\n").append("Host: oracle.example:8080\r\n");
        head.append("x-case: ").append(c.id).append("\r\nx-side: ").append(side).append("\r\n");
        head.append("x-filter: ").append(c.filter).append("\r\n");
        if (c.forced != null) {
            head.append("x-mode: ").append(c.forced).append("\r\n");
        }
        for (String[] header : c.headers) {
            head.append(header[0]).append(": ").append(header[1]).append("\r\n");
        }
        if (!c.keepAlive && !c.http10) {
            head.append("Connection: close\r\n");
        }
        if (c.framing == Framing.LENGTH || c.framing == Framing.LENGTH_AND_CHUNKED) {
            head.append("Content-Length: ").append(c.body.length).append("\r\n");
        }
        boolean chunked = c.framing == Framing.CHUNKED || c.framing == Framing.LENGTH_AND_CHUNKED;
        if (chunked) {
            head.append("Transfer-Encoding: chunked\r\n");
        }
        out.writeBytes(head.append("\r\n").toString().getBytes(StandardCharsets.ISO_8859_1));
        if (!chunked) {
            out.writeBytes(c.body);
            return out.toByteArray();
        }
        int at = 0;
        for (int chunk : c.chunks) {
            out.writeBytes((Integer.toHexString(chunk) + "\r\n").getBytes(StandardCharsets.US_ASCII));
            out.write(c.body, at, chunk);
            out.writeBytes("\r\n".getBytes(StandardCharsets.US_ASCII));
            at += chunk;
        }
        out.writeBytes((c.trailers ? "0\r\nX-Trailer: t\r\n\r\n" : "0\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
        return out.toByteArray();
    }

    /** The wire header frame ({@code [u32 BE length | JSON]}) the Rust side emits for the answer. */
    static byte[] answerHead(Case c) {
        StringBuilder json = new StringBuilder("{\"v\":1,\"status\":").append(c.status).append(",\"headers\":{");
        Map<String, List<String>> grouped = new LinkedHashMap<>();
        c.answerHeaders.forEach(h -> grouped.computeIfAbsent(h[0], k -> new ArrayList<>()).add(h[1]));
        String comma = "";
        for (Map.Entry<String, List<String>> header : grouped.entrySet()) {
            json.append(comma).append(quote(header.getKey())).append(':');
            comma = ",";
            if (header.getValue().size() == 1) {
                json.append(quote(header.getValue().get(0)));
            } else {
                json.append(header.getValue().stream().map(ServletProxyCorpus::quote).toList().toString()
                        .replace("\", \"", "\",\""));
            }
        }
        byte[] header = json.append("},\"metadata\":{\"version\":\"0.10.1\"}}").toString()
                .getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + header.length).putInt(header.length).put(header).array();
    }

    static byte[] answerWire(Case c) {
        byte[] head = answerHead(c);
        byte[] wire = Arrays.copyOf(head, head.length + c.answer.length);
        System.arraycopy(c.answer, 0, wire, head.length, c.answer.length);
        return wire;
    }

    private static String quote(String value) {
        StringBuilder out = new StringBuilder("\"");
        for (char ch : value.toCharArray()) {
            if (ch == '"' || ch == '\\') {
                out.append('\\');
            }
            out.append(ch);
        }
        return out.append('"').toString();
    }

    // ── Model of what Rust must receive ─────────────────────────────────

    private static final Set<String> HOP_BY_HOP = Set.of("connection", "keep-alive", "proxy-authenticate",
            "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade");

    /**
     * Path parameters ({@code ;v=1}) are the container's: Rust gets the raw path
     * without them. Below a servlet path, which ends behind the last segment
     * that resolves to it ({@code /v1/./x}, {@code /v1/a/../x}), so do the
     * segments up to there.
     */
    static String expectedPath(Case c) {
        String path = c.path().replaceAll(";[^/]*", "");
        if (!c.prefix.isEmpty()) {
            int depth = 0;
            int at = 0;
            int below = 0;
            for (String segment : path.substring(1).split("/", -1)) {
                at += 1 + segment.length();
                String plain = segment.replaceAll("(?i)%2e", ".");
                if (plain.isEmpty()) {
                    continue;
                }
                depth += plain.equals("..") ? -1 : plain.equals(".") ? 0 : 1;
                if (depth == 0) {
                    below = at;
                }
            }
            path = path.substring(below);
        }
        return path.isEmpty() ? "/" : path;
    }

    static String expectedApp(Case c) {
        return c.header("X-Vespera-App");
    }

    static boolean appIsHidden(Case c) {
        return "hidden".equals(expectedApp(c));
    }

    /** The client's request id when it is usable, else {@code null}: the proxy makes one up. */
    static String clientRequestId(Case c) {
        String sent = c.header("X-Request-Id");
        return sent != null && sent.matches("[\\x21-\\x7e]{1,128}") ? sent : null;
    }

    /** Everything Rust must see except {@code content-length} and the request id, name to joined value. */
    static Map<String, String> expectedHeaders(Case c, String side) {
        List<String[]> sent = new ArrayList<>();
        sent.add(new String[] {"host", "oracle.example:8080"});
        sent.add(new String[] {"x-case", Integer.toString(c.id)});
        sent.add(new String[] {"x-side", side});
        sent.add(new String[] {"x-filter", c.filter.toString()});
        if (c.forced != null) {
            sent.add(new String[] {"x-mode", c.forced.toString()});
        }
        sent.addAll(c.headers);
        if (c.filter == Filter.WRAPS_REQUEST) {
            sent.add(new String[] {"x-added-by-filter", "yes"});
        }
        Set<String> dropped = new HashSet<>(HOP_BY_HOP);
        for (String[] header : sent) {
            if (header[0].equalsIgnoreCase("connection")) {
                for (String token : header[1].split(",")) {
                    dropped.add(token.trim().toLowerCase(Locale.ROOT));
                }
            }
        }
        dropped.addAll(List.of("x-vespera-app", "x-request-id", "content-length"));
        Map<String, String> expected = new LinkedHashMap<>();
        for (String[] header : sent) {
            String name = header[0].toLowerCase(Locale.ROOT);
            if (!dropped.contains(name)) {
                expected.merge(name, header[1].strip(), (a, b) -> a + (name.equals("cookie") ? "; " : ", ") + b);
            }
        }
        return expected;
    }

    /** The {@code content-length} Rust must see: the client's, unless the body was sent chunked. */
    static String expectedLength(Case c) {
        return c.framing == Framing.LENGTH ? Integer.toString(c.body.length) : null;
    }

    private static boolean safe(Case c) {
        return c.method.equals("GET") || c.method.equals("HEAD");
    }

    static boolean form(Case c) {
        String type = c.header("Content-Type");
        return type != null && type.startsWith("application/x-www-form-urlencoded");
    }

    /** A filter's {@code getParameterMap()} parses a multipart body into parts, for every method. */
    static boolean parsedMultipart(Case c) {
        String type = c.header("Content-Type");
        return c.filter == Filter.READS_PARAMETERS && type != null && type.startsWith("multipart/")
                && c.body.length > 0;
    }

    /**
     * A parsed multipart body cannot be forwarded: documented as a 500. A chunked one that is
     * streamed to Rust is only found out when the handler reads it.
     */
    static boolean foundConsumedByReading(Case c) {
        return parsedMultipart(c) && c.framing != Framing.LENGTH
                && expectedMode(c) == DispatchMode.BIDIRECTIONAL_STREAMING;
    }

    /** Spring's {@code FormContentFilter} consumed the form, and the query keeps its parameters from being read. */
    static boolean unreadableForm(Case c) {
        return form(c) && c.body.length > 0 && Set.of("PUT", "PATCH", "DELETE").contains(c.method)
                && (c.query().equals("%zz") || c.query().endsWith("&=&&"));
    }

    /** The mode the README documents for this request on a platform thread. */
    static DispatchMode expectedMode(Case c) {
        DispatchMode mode = c.forced;
        if (mode == null) {
            // HTTP/1.x: neither Content-Length nor Transfer-Encoding is no body, which the proxy asks for safe methods only.
            boolean bodyless = c.framing == Framing.NONE && safe(c) || c.framing == Framing.LENGTH && c.body.length == 0;
            boolean declared = c.framing == Framing.LENGTH;
            boolean small = bodyless || declared && c.body.length <= 256 * 1024;
            String accept = c.header("Accept");
            boolean streaming = accept != null && !accept.contains("q=0")
                    && (accept.contains("text/event-stream") || accept.contains("ndjson"))
                    || accept != null && accept.contains("ndjson;q=0.5");
            if (streaming) {
                mode = small ? DispatchMode.STREAMING : DispatchMode.BIDIRECTIONAL_STREAMING;
            } else if (safe(c)) {
                mode = bodyless || declared && c.body.length <= 1024 * 1024
                        ? DispatchMode.DIRECT : DispatchMode.BIDIRECTIONAL_STREAMING;
            } else {
                mode = small ? DispatchMode.DIRECT : DispatchMode.BIDIRECTIONAL_STREAMING;
            }
        }
        return mode == DispatchMode.BIDIRECTIONAL_STREAMING && form(c) ? DispatchMode.STREAMING : mode;
    }
}
