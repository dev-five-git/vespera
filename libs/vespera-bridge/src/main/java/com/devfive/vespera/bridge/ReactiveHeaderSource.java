package com.devfive.vespera.bridge;

import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpRequest;

import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.function.BiConsumer;

/**
 * The request headers + connection facts {@link VesperaReactiveProxyHandler}
 * forwards to Rust — the WebFlux twin of {@link ProxyHeaderSource}: the
 * {@link HeaderPolicy} hop-by-hop / {@code Connection}-nominated filter, minus
 * the app-selection header, the request-id header replaced by the resolved
 * id, repeated headers joined ({@code ", "}, {@code "; "} for {@code cookie}),
 * plus the client's {@code remote_addr} / {@code scheme} and the trusted
 * principal. Servlet-free.
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveHeaderSource implements VesperaBridge.HeaderSource {
    private final HttpHeaders headers;
    private final String excludedHeader;
    private final String requestIdHeader;
    private final String requestId;
    private final String remoteAddr;
    private final String scheme;
    private final VesperaPrincipal principal;
    /** Replacement {@code content-length} (a rebuilt form body), or {@code null}. */
    private final String contentLength;

    ReactiveHeaderSource(ServerHttpRequest request, String excludedHeader,
            String requestIdHeader, String requestId, VesperaPrincipal principal) {
        this(request, excludedHeader, requestIdHeader, requestId, principal, null);
    }

    /**
     * @param excludedHeader  lower-case header to drop (the app selector), or {@code null}
     * @param requestIdHeader lower-case request-id header, or {@code null} when disabled
     * @param requestId       id forwarded under {@code requestIdHeader} (replacing the client's)
     * @param principal       trusted principal, or {@code null}
     * @param contentLength   replacement {@code content-length} value, or {@code null}
     */
    ReactiveHeaderSource(ServerHttpRequest request, String excludedHeader,
            String requestIdHeader, String requestId, VesperaPrincipal principal, String contentLength) {
        this.contentLength = contentLength;
        this.headers = request.getHeaders();
        this.excludedHeader = excludedHeader;
        this.requestIdHeader = requestId == null ? null : requestIdHeader;
        this.requestId = requestId;
        this.remoteAddr = remoteAddr(request.getRemoteAddress());
        this.scheme = scheme(request);
        this.principal = principal;
    }

    @Override
    public void writeTo(VesperaBridge.HeaderSink sink) {
        headers.forEach(new Emitter(sink, connectionTokens(headers)));
        if (requestIdHeader != null) {
            sink.put(requestIdHeader, requestId);
        }
    }

    /** Up to this many forwarded names, a repeated name is found by a linear scan (no set). */
    static final int DUPLICATE_SCAN_LIMIT = HeaderPolicy.DUPLICATE_SCAN_LIMIT;

    /**
     * The per-request {@code forEach} visitor: filters, de-duplicates and
     * forwards. A multi-map adapter (e.g. Netty's) may list one name in several
     * spellings, each mapping to ALL values: the name is forwarded once. The
     * forwarded lower-case names are remembered in a small array scanned
     * linearly (an identity hit first: canonical names are shared constants),
     * and in a set only past {@link #DUPLICATE_SCAN_LIMIT} names.
     */
    private final class Emitter implements BiConsumer<String, List<String>> {
        private final VesperaBridge.HeaderSink sink;
        private final Set<String> connectionTokens;
        private String[] forwarded;
        private int count;
        private Set<String> overflow;

        Emitter(VesperaBridge.HeaderSink sink, Set<String> connectionTokens) {
            this.sink = sink;
            this.connectionTokens = connectionTokens;
        }

        @Override
        public void accept(String name, List<String> values) {
            String known = HeaderPolicy.knownLowerHeaderName(name);
            String lower = known != null ? known : name.toLowerCase(Locale.ROOT);
            if (HeaderPolicy.isHopByHopResponseHeader(lower)
                    || HeaderPolicy.isConnectionNominatedHeader(lower, connectionTokens)
                    || lower.equals(excludedHeader)
                    || lower.equals(requestIdHeader)
                    || !firstSighting(lower)) {
                return;
            }
            sink.put(lower, contentLength != null && lower.equals("content-length")
                    ? contentLength : join(lower, values));
        }

        /** Records {@code lower}; {@code false} when it was already forwarded. */
        private boolean firstSighting(String lower) {
            if (overflow != null) {
                return overflow.add(lower);
            }
            String[] seen = forwarded;
            for (int i = 0; i < count; i++) {
                String other = seen[i];
                if (other == lower || other.equals(lower)) {
                    return false;
                }
            }
            if (count == DUPLICATE_SCAN_LIMIT) {
                overflow = new HashSet<>(4 * DUPLICATE_SCAN_LIMIT);
                for (int i = 0; i < count; i++) {
                    overflow.add(seen[i]);
                }
                forwarded = null;
                return overflow.add(lower);
            }
            if (seen == null) {
                seen = forwarded = new String[DUPLICATE_SCAN_LIMIT];
            }
            seen[count++] = lower;
            return true;
        }
    }

    /**
     * The tokens of every {@code Connection} field line, read raw (as
     * {@code HttpHeaders.get("connection")} returns them, every spelling of the
     * name) and fed to the same {@link HeaderPolicy#addConnectionTokens}
     * tokenizer as before — the token set a full {@code forEach} collected, by
     * construction — without a second walk over every header. A request without
     * {@code Connection} costs one allocation-free lookup.
     */
    static Set<String> connectionTokens(HttpHeaders headers) {
        Set<String> tokens = null;
        List<String> lines = ReactiveHeaderLines.get(headers, HttpHeaders.CONNECTION);
        for (int i = 0, n = lines.size(); i < n; i++) {
            String value = lines.get(i);
            if (value != null) {
                tokens = HeaderPolicy.addConnectionTokens(tokens, value);
            }
        }
        return tokens;
    }

    /** Joins repeated values per RFC 9110 ({@code "; "} for {@code cookie}, RFC 6265). */
    static String join(String lowerName, List<String> values) {
        if (values == null || values.isEmpty()) {
            return "";
        }
        if (values.size() == 1) {
            String only = values.get(0);
            return only == null ? "" : only;
        }
        String separator = lowerName.equals("cookie") ? "; " : ", ";
        // Separator before every value after the first, even when the leading
        // values are empty (HeaderPolicy.joinHeaderValues does the same).
        StringBuilder sb = new StringBuilder();
        boolean first = true;
        for (String value : values) {
            if (!first) {
                sb.append(separator);
            }
            first = false;
            sb.append(value == null ? "" : value);
        }
        return sb.toString();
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

    /**
     * {@code ip:port} of the client (after any {@code ForwardedHeaderTransformer}
     * rewrite), IPv6 bracketed; {@code null} when unknown: no address, or no
     * client port ({@code 0}, or negative). An unknown port is never sent as
     * {@code :0}: that names a port the client never had, so the whole
     * {@code remote_addr} is omitted instead (the servlet source does the same).
     *
     * <p>The text of a resolved address is remembered ({@link #REMOTE_ADDRS}):
     * a keep-alive connection hands every request the same address, and
     * formatting it ({@code InetAddress.getHostAddress()} plus the
     * concatenation) allocated two strings per request.
     */
    static String remoteAddr(InetSocketAddress address) {
        if (address == null || address.getPort() <= 0) {
            return null;
        }
        // Only the JDK class itself (a subclass could answer differently per call), and only
        // a resolved address: its text depends on nothing but what equals() compares (address
        // bytes + port; an IPv6 scope id is dropped from the text). An unresolved host name is
        // forwarded as spelled, while equals() ignores its case.
        if (address.getClass() != InetSocketAddress.class || address.getAddress() == null) {
            return formatRemoteAddr(address);
        }
        RemoteAddr[] cache = REMOTE_ADDRS;
        int slot = (address.hashCode() * 0x9E3779B9) >>> (Integer.SIZE - REMOTE_ADDR_SLOT_BITS);
        RemoteAddr cached = cache[slot];
        if (cached != null && (cached.address == address || cached.address.equals(address))) {
            return cached.text;
        }
        String text = formatRemoteAddr(address);
        if (text != null) {
            cache[slot] = new RemoteAddr(address, text);
        }
        return text;
    }

    static final int REMOTE_ADDR_SLOT_BITS = 10;

    /**
     * Direct-mapped cache of {@link #remoteAddr} texts, one entry per slot (a
     * newer address replaces the older one): bounded, lock-free, no eviction
     * bookkeeping. Entries are immutable, so the unsynchronised reads and
     * writes are safe (a lost write only costs one more formatting).
     */
    private static final RemoteAddr[] REMOTE_ADDRS = new RemoteAddr[1 << REMOTE_ADDR_SLOT_BITS];

    private record RemoteAddr(InetSocketAddress address, String text) {}

    /** {@link #remoteAddr} without the cache. */
    static String formatRemoteAddr(InetSocketAddress address) {
        if (address == null || address.getPort() <= 0) {
            return null;
        }
        InetAddress ip = address.getAddress();
        String host = ip != null ? ip.getHostAddress() : address.getHostString();
        if (host == null || host.isEmpty()) {
            return null;
        }
        int zone = host.indexOf('%');
        if (zone >= 0 && host.indexOf(':') >= 0) {
            // IPv6 scope id (fe80::1%eth0) is not part of a socket address literal.
            host = host.substring(0, zone);
        }
        // One concatenation either way (no intermediate bracketed string).
        return host.indexOf(':') >= 0 && host.charAt(0) != '['
                ? "[" + host + "]:" + address.getPort()
                : host + ":" + address.getPort();
    }

    /** {@code https} / {@code http} from the request URI (falls back to the TLS session). */
    static String scheme(ServerHttpRequest request) {
        String scheme = request.getURI().getScheme();
        if ("https".equalsIgnoreCase(scheme) || "wss".equalsIgnoreCase(scheme)) {
            return "https";
        }
        if ("http".equalsIgnoreCase(scheme) || "ws".equalsIgnoreCase(scheme)) {
            return "http";
        }
        return request.getSslInfo() != null ? "https" : "http";
    }
}
