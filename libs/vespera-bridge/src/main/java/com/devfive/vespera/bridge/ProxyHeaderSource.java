package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import org.slf4j.Logger;

import java.util.List;

/**
 * The {@link ProxyExchange} of a servlet request, which is also the request
 * headers + connection facts {@link VesperaProxyController}
 * forwards to Rust: the {@link HeaderPolicy} filter, minus the app-selection
 * header, with {@code content-length} replaced when the buffered body was
 * rebuilt, the request-id header replaced by the resolved id, a {@code host}
 * for an HTTP/2 request ({@link #authority}), and the client's
 * {@code remote_addr} / {@code scheme}, plus the trusted principal.
 *
 * <p>It is also the {@link VesperaBridge.HeaderSink} the {@link HeaderPolicy}
 * filter emits into (it filters and forwards to the encoder's sink), so a
 * request builds no per-request lambda; and it hands the client address over
 * as host + port ({@link VesperaWireCodec.SplitRemoteAddr}), so no joined
 * {@code host:port} string is built. One object instead of two per request;
 * the connection facts are asked for when they are written, not kept.
 *
 * <p>Package-private: an internal collaborator of the proxy controller.
 * Only the request thread encodes from it.
 */
final class ProxyHeaderSource extends ProxyExchange
        implements VesperaBridge.HeaderSource, VesperaBridge.HeaderSink, VesperaWireCodec.SplitRemoteAddr {
    private final HttpServletRequest request;
    private final String excludedHeader;
    private final String requestIdHeader;
    private String contentLength;
    private VesperaPrincipal principal;
    /** The encoder's sink while {@link #writeTo} runs. */
    private VesperaBridge.HeaderSink downstream;

    /**
     * @param excludedHeader  lower-case header to drop (the app selector), or {@code null}
     * @param requestIdHeader lower-case request-id header, or {@code null} when disabled
     * @param requestId       id forwarded under {@code requestIdHeader} (replacing the client's)
     */
    ProxyHeaderSource(Logger log, List<DispatchObserver> observers, AppTags appTags,
            HttpServletRequest request, String excludedHeader, String requestIdHeader, String requestId) {
        super(log, observers, appTags, request.getMethod(), requestId);
        this.request = request;
        this.excludedHeader = excludedHeader;
        this.requestIdHeader = requestId == null ? null : requestIdHeader;
    }

    /** Only the headers, with everything {@link #forward} adds (tests, benches). */
    ProxyHeaderSource(HttpServletRequest request, String excludedHeader, String contentLength,
            String requestIdHeader, String requestId, VesperaPrincipal principal) {
        this(null, List.of(), null, request, excludedHeader, requestIdHeader, requestId);
        forward(contentLength, principal);
    }

    /**
     * What to forward besides the client's own headers.
     *
     * @param contentLength replacement {@code content-length} value, or {@code null}
     * @param principal     trusted principal from the {@link PrincipalResolver}, or {@code null}
     */
    ProxyHeaderSource forward(String contentLength, VesperaPrincipal principal) {
        this.contentLength = contentLength;
        this.principal = principal;
        return this;
    }

    @Override
    public void writeTo(VesperaBridge.HeaderSink sink) {
        VesperaBridge.HeaderSink previous = downstream;
        downstream = sink;
        try {
            if (sink instanceof ExposedByteArrayOutputStream buffer) {
                // The encoder's per-thread buffer lends its name scratch.
                buffer.giveBackNamePairs(
                        HeaderPolicy.forEachRequestHeader(request, this, buffer.takeNamePairs()));
            } else {
                HeaderPolicy.forEachRequestHeader(request, this);
            }
            String protocol = request.getProtocol();
            if (protocol != null && protocol.length() > 5 && protocol.charAt(5) > '1'
                    && request.getHeader("host") == null) {
                String authority = authority();
                if (authority != null) {
                    put("host", authority);
                }
            }
        } finally {
            downstream = previous;
        }
        if (requestIdHeader != null) {
            sink.put(requestIdHeader, requestId);
        }
    }

    /**
     * The {@code Host} value of an {@code HTTP/2} (or later) request, which names its target in
     * {@code :authority} instead: Tomcat shows that as server name and port only. RFC 9113 8.3.1
     * asks whoever passes the request on to write the header; axum's {@code Host} extractor needs it.
     */
    private String authority() {
        String host = remoteHost(request.getServerName());
        int port = request.getServerPort();
        return host == null || port <= 0 || port == ("https".equals(scheme()) ? 443 : 80) ? host : host + ":" + port;
    }

    /** The {@link HeaderPolicy} filter's output: drop the selector / request id, swap the length. */
    @Override
    public void put(String name, String value) {
        if (name.equals(excludedHeader) || name.equals(requestIdHeader)) {
            return;
        }
        downstream.put(name, contentLength != null && name.equals("content-length") ? contentLength : value);
    }

    @Override
    public String remoteAddr() {
        return remoteAddr(request);
    }

    /** Bracketed when IPv6; {@code null} when the container reports no usable address or port. */
    @Override
    public String remoteHost() {
        return request.getRemotePort() > 0 ? remoteHost(request.getRemoteAddr()) : null;
    }

    @Override
    public int remotePort() {
        return request.getRemotePort();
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
     * {@code ip:port} as the servlet container reports it (after any
     * {@code RemoteIpValve} / {@code ForwardedHeaderFilter} rewrite), IPv6
     * bracketed; {@code null} when the container reports no address or no
     * client port ({@code -1} or {@code 0}). An unknown port is never sent as
     * {@code :0}: that names a port the client never had, so the whole
     * {@code remote_addr} is omitted instead.
     */
    static String remoteAddr(HttpServletRequest request) {
        int port = request.getRemotePort();
        String host = port > 0 ? remoteHost(request.getRemoteAddr()) : null;
        return host == null ? null : host + ":" + port;
    }

    /**
     * The host part of {@code remote_addr}: IPv6 bracketed, without a scope
     * id; {@code null} when there is no usable address. Plain IPv4 / host
     * values are returned as they are (no copy).
     */
    static String remoteHost(String addr) {
        if (addr == null || addr.isEmpty()) {
            return null;
        }
        if (addr.charAt(0) == '[' && addr.endsWith("]")) {
            addr = addr.substring(1, addr.length() - 1);
        }
        int zone = addr.indexOf('%');
        if (zone >= 0 && addr.indexOf(':') >= 0) {
            // IPv6 scope id (fe80::1%eth0) is not part of a socket address
            // literal: Rust would reject the whole value (as the WebFlux
            // source does, see ReactiveHeaderSource#remoteAddr).
            addr = addr.substring(0, zone);
        }
        if (addr.isEmpty()) {
            return null;
        }
        return addr.indexOf(':') >= 0 ? "[" + addr + "]" : addr;
    }

    /** {@code https} / {@code http} (falls back to {@link HttpServletRequest#isSecure()}). */
    static String scheme(HttpServletRequest request) {
        String scheme = request.getScheme();
        if ("https".equalsIgnoreCase(scheme)) {
            return "https";
        }
        if ("http".equalsIgnoreCase(scheme)) {
            return "http";
        }
        return request.isSecure() ? "https" : "http";
    }
}
