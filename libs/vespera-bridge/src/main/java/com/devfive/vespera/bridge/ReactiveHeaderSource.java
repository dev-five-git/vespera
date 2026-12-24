package com.devfive.vespera.bridge;

import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpRequest;

import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.util.Arrays;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Map;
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
 * <p>The header lines are read once, when the source is created: on
 * reactor-netty straight from the received entries
 * ({@link ReactorNettyRequest}: one iterator), otherwise through
 * {@code HttpHeaders.forEach} (this object is the visitor).
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveHeaderSource implements VesperaBridge.HeaderSource, BiConsumer<String, List<String>> {
    private static final String CONTENT_LENGTH = "content-length";

    private final ServerHttpRequest request;
    private final String excludedHeader;
    private final String requestIdHeader;
    private final String requestId;
    private VesperaPrincipal principal;
    /** Replacement {@code content-length} (a rebuilt form body), or {@code null}. */
    private String contentLength;

    /**
     * The fields to forward in the order they were first seen, two slots each:
     * the lower-case name and its value ({@link String}; a
     * {@link StringBuilder} joining the values of a repeated name).
     */
    private Object[] fields;
    /** Slots of {@link #fields} in use. */
    private int used;
    /**
     * One bit per name in {@link #fields}, picked by its hash: a name whose
     * bit is clear is new, so the common request compares no two names.
     */
    private long seen;
    /** Where each name is in {@link #fields}, past {@link #DUPLICATE_SCAN_LIMIT} names only. */
    private Map<String, Integer> index;
    /** Names the {@code Connection} lines nominate (hop-by-hop for this request), or {@code null}. */
    private Set<String> connectionTokens;

    /**
     * @param excludedHeader  lower-case header to drop (the app selector), or {@code null}
     * @param requestIdHeader lower-case request-id header, or {@code null} when disabled
     * @param requestId       id forwarded under {@code requestIdHeader} (replacing the client's)
     */
    ReactiveHeaderSource(ServerHttpRequest request, String excludedHeader,
            String requestIdHeader, String requestId) {
        this.request = request;
        this.excludedHeader = excludedHeader;
        this.requestIdHeader = requestId == null ? null : requestIdHeader;
        this.requestId = requestId;
        Object netty = ReactorNettyRequest.headers(request);
        if (netty != null) {
            fields = new Object[2 * ReactorNettyRequest.size(netty)];
            Iterator<Map.Entry<CharSequence, CharSequence>> lines = ReactorNettyRequest.entries(netty);
            while (lines.hasNext()) {
                Map.Entry<CharSequence, CharSequence> line = lines.next();
                line(line.getKey(), line.getValue());
            }
        } else {
            fields = new Object[2 * TYPICAL_NAMES];
            request.getHeaders().forEach(this);
        }
    }

    /**
     * What the body read decides: the trusted principal and a replacement
     * {@code content-length} value ({@code null}: none, the client's own).
     */
    ReactiveHeaderSource with(VesperaPrincipal resolved, String replacedContentLength) {
        principal = resolved;
        contentLength = replacedContentLength;
        return this;
    }

    @Override
    public void writeTo(VesperaBridge.HeaderSink sink) {
        Object[] all = fields;
        for (int i = 0; i < used; i += 2) {
            String name = (String) all[i];
            if (!HeaderPolicy.isConnectionNominatedHeader(name, connectionTokens)) {
                sink.put(name, contentLength != null && name.equals(CONTENT_LENGTH)
                        ? contentLength : all[i + 1].toString());
            }
        }
        if (requestIdHeader != null) {
            sink.put(requestIdHeader, requestId);
        }
    }

    /**
     * What the client sent for the lower-case {@code name}: {@code null} when
     * absent (or never forwarded), the {@link String} of its only line, else
     * the joined lines (not a {@link String}).
     */
    Object received(String name) {
        int at = indexOf(name);
        return at < 0 ? null : fields[at + 1];
    }

    /** Up to this many forwarded names, a repeated name is found by a linear scan (no map). */
    static final int DUPLICATE_SCAN_LIMIT = 64;

    /** Names there is room for before {@link #fields} grows, when their number is not known up front. */
    private static final int TYPICAL_NAMES = 16;

    /** One received field line (reactor-netty). */
    private void line(CharSequence rawName, CharSequence rawValue) {
        HeaderName name = HeaderName.of(rawName);
        String value = rawValue == null ? "" : rawValue.toString();
        if (name.hopByHop) {
            if (name.connection) {
                connectionTokens = HeaderPolicy.addConnectionTokens(connectionTokens, value);
            }
            return;
        }
        String lower = name.lower;
        if (replaced(lower)) {
            return;
        }
        int at = indexOf(lower);
        if (at < 0) {
            add(lower, value);
            return;
        }
        Object earlier = fields[at + 1];
        StringBuilder joined = earlier instanceof StringBuilder builder
                ? builder : new StringBuilder((String) earlier);
        fields[at + 1] = joined.append(separator(lower)).append(value);
    }

    /**
     * One name with all its values ({@code HttpHeaders.forEach}). A multi-map
     * adapter (e.g. Netty's) may list one name in several spellings, each
     * mapping to ALL values: the name is taken once.
     */
    @Override
    public void accept(String rawName, List<String> values) {
        HeaderName name = HeaderName.of(rawName);
        if (name.hopByHop) {
            if (name.connection && values != null) {
                for (String value : values) {
                    if (value != null) {
                        connectionTokens = HeaderPolicy.addConnectionTokens(connectionTokens, value);
                    }
                }
            }
            return;
        }
        String lower = name.lower;
        if (!replaced(lower) && indexOf(lower) < 0) {
            add(lower, joined(lower, values));
        }
    }

    /** Whether the client's value never reaches Rust: the app selector, the request id. */
    private boolean replaced(String lower) {
        return lower.equals(excludedHeader) || lower.equals(requestIdHeader);
    }

    /** The slot of {@code lower} in {@link #fields}, or {@code -1}. */
    private int indexOf(String lower) {
        if ((seen & 1L << lower.hashCode()) == 0) {
            return -1;
        }
        if (index != null) {
            Integer at = index.get(lower);
            return at == null ? -1 : at;
        }
        Object[] all = fields;
        for (int i = 0; i < used; i += 2) {
            Object other = all[i];
            // Mostly the same String (HeaderName remembers them).
            if (other == lower || other.equals(lower)) {
                return i;
            }
        }
        return -1;
    }

    private void add(String lower, Object value) {
        int at = used;
        if (at == 2 * DUPLICATE_SCAN_LIMIT) {
            index = new HashMap<>(4 * DUPLICATE_SCAN_LIMIT);
            for (int i = 0; i < at; i += 2) {
                index.put((String) fields[i], i);
            }
        }
        if (index != null) {
            index.put(lower, at);
        }
        if (at == fields.length) {
            fields = Arrays.copyOf(fields, Math.max(2 * TYPICAL_NAMES, 2 * at));
        }
        fields[at] = lower;
        fields[at + 1] = value;
        used = at + 2;
        seen |= 1L << lower.hashCode();
    }

    /**
     * What the forwarding needs to know about one header name. The names of
     * past requests are remembered: Netty parses every name into a new
     * object, whose {@code toString()} (and its lower-case copy) would
     * otherwise be made for each header of each request.
     */
    private record HeaderName(String lower, boolean hopByHop, boolean connection) {
        /**
         * Direct-mapped, one name per slot (a newer name replaces the older
         * one) of at most {@link #MAX_LENGTH} characters: bounded whatever
         * names clients send, lock-free. Entries are immutable, so the
         * unsynchronised reads and writes are safe (a lost write only costs
         * one more lookup).
         */
        private static final HeaderName[] REMEMBERED = new HeaderName[1 << SLOT_BITS];

        static HeaderName of(CharSequence name) {
            // Cached by the String or Netty's AsciiString; any hash will do, equal names of
            // different types or spellings may just take two slots.
            int slot = (name.hashCode() * 0x9E3779B9) >>> (Integer.SIZE - SLOT_BITS);
            HeaderName remembered = REMEMBERED[slot];
            if (remembered != null && isLowerCaseOf(remembered.lower, name)) {
                return remembered;
            }
            String text = name.toString();
            String known = HeaderPolicy.knownLowerHeaderName(text);
            String lower = known != null ? known : text.toLowerCase(Locale.ROOT);
            HeaderName fresh = new HeaderName(
                    lower, HeaderPolicy.isHopByHopResponseHeader(lower), lower.equals("connection"));
            if (lower.length() <= MAX_LENGTH) {
                REMEMBERED[slot] = fresh;
            }
            return fresh;
        }

        /** Whether {@code name} is {@code lower} but for the case of ASCII letters. */
        private static boolean isLowerCaseOf(String lower, CharSequence name) {
            int length = name.length();
            if (length != lower.length()) {
                return false;
            }
            for (int i = 0; i < length; i++) {
                char c = name.charAt(i);
                char l = lower.charAt(i);
                if (c != l && (c < 'A' || c > 'Z' || c + ('a' - 'A') != l)) {
                    return false;
                }
            }
            return true;
        }
    }

    /** {@code 1 << SLOT_BITS} names are remembered ({@link HeaderName}). */
    static final int SLOT_BITS = 8;
    /** Longest name remembered. */
    static final int MAX_LENGTH = 64;

    /** Joins repeated values per RFC 9110 ({@code "; "} for {@code cookie}, RFC 6265). */
    static String join(String lowerName, List<String> values) {
        return joined(lowerName, values).toString();
    }

    private static String separator(String lowerName) {
        return lowerName.equals("cookie") ? "; " : ", ";
    }

    /** {@link #join}, as {@link #received} tells it: a {@link String} for at most one value. */
    private static Object joined(String lowerName, List<String> values) {
        if (values == null || values.isEmpty()) {
            return "";
        }
        if (values.size() == 1) {
            String only = values.get(0);
            return only == null ? "" : only;
        }
        String separator = separator(lowerName);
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
        return sb;
    }

    @Override
    public String remoteAddr() {
        return remoteAddr(request.getRemoteAddress());
    }

    @Override
    public String scheme() {
        return scheme(request);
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
