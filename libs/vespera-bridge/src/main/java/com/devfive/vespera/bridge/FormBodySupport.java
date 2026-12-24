package com.devfive.vespera.bridge;

import jakarta.servlet.ServletInputStream;
import jakarta.servlet.http.HttpServletRequest;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpStatus;
import org.springframework.web.server.ResponseStatusException;

import java.io.InputStream;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Recovers {@code application/x-www-form-urlencoded} request bodies that the
 * servlet stack consumed before the proxy could read them.
 *
 * <p>Spring's {@code FormContentFilter} parses PUT/PATCH/DELETE form bodies
 * into request parameters, and any {@code getParameter} call (e.g. Spring
 * Security's {@code CsrfFilter}) makes the container parse a POST form body —
 * either way {@code getInputStream()} is drained by the time the proxy reads
 * it, and Rust would receive an empty body.  The parameters survive, so the
 * body is rebuilt from {@link HttpServletRequest#getParameterMap()} minus the
 * query-string parameters (the container lists those first for each name),
 * re-encoded in the charset they were decoded with — the request's character
 * encoding, else the decoder's default (ISO-8859-1 for container-parsed POST
 * bodies, UTF-8 for {@code FormContentFilter}) — so the bytes match the
 * original body.
 * Disabling {@code FormContentFilter} instead would change the host app's
 * behaviour, so the proxy repairs the body on its side.
 *
 * <p>Parameter order is preserved per name and by first appearance of each
 * name; interleaving across names ({@code a=1&b=2&a=3}) cannot be recovered
 * and comes back grouped ({@code a=1&a=3&b=2}).
 */
final class FormBodySupport {

    private static final Logger log = LoggerFactory.getLogger(FormBodySupport.class);

    private static final String FORM_URLENCODED = "application/x-www-form-urlencoded";

    /** Body of the proxy's {@code 500} for a form body a servlet filter drained before the proxy read it. */
    static final String CONSUMED_MSG = "vespera: the form request body was consumed before the proxy could "
            + "forward it (a servlet Filter drained it without calling getParameter())";

    /** Body of the proxy's {@code 400} for a consumed form body whose parameters the container cannot parse. */
    static final String UNREADABLE_PARAMETERS_MSG =
            "the request parameters (query string or form body) could not be parsed";

    private static final AtomicBoolean WARNED = new AtomicBoolean();

    private FormBodySupport() {}

    /** Whether the request declares an {@code application/x-www-form-urlencoded} body. */
    static boolean isFormUrlEncoded(HttpServletRequest request) {
        String contentType = request.getContentType();
        return contentType != null
                && contentType.strip().regionMatches(true, 0, FORM_URLENCODED, 0, FORM_URLENCODED.length());
    }

    /**
     * Whether the servlet stream was already at its end before the proxy read a byte
     * ({@link ServletInputStream#isFinished()}, no blocking read), i.e. a servlet filter drained the
     * body. False when the stream is not a servlet stream or cannot tell, so a short body then keeps
     * the client-side {@code 400}.
     */
    static boolean drainedBeforeRead(InputStream in) {
        if (!(in instanceof ServletInputStream servlet)) {
            return false;
        }
        try {
            return servlet.isFinished();
        } catch (RuntimeException unsupported) {
            return false;
        }
    }

    /**
     * The proxy's {@code 500} for a form body a servlet filter drained with no parameters to rebuild
     * it from, with a one-time WARN (DEBUG afterwards) naming the fix. The server consumed the body,
     * so the client must not be blamed for it.
     */
    static ResponseStatusException consumed(HttpServletRequest request) {
        String hint = "{} {}: form body was already consumed (drained by a servlet Filter) before the vespera "
                + "proxy ran, so it cannot be forwarded to Rust; answering 500. Check for a Filter reading the "
                + "request body without calling getParameter(), and exclude the proxied paths from it.";
        if (WARNED.compareAndSet(false, true)) {
            log.warn(hint, request.getMethod(), request.getRequestURI());
        } else if (log.isDebugEnabled()) {
            log.debug(hint, request.getMethod(), request.getRequestURI());
        }
        return new ResponseStatusException(HttpStatus.INTERNAL_SERVER_ERROR, CONSUMED_MSG);
    }

    /**
     * Return {@code body}, or the form body rebuilt from the request parameters
     * when {@code body} is a form body the servlet stack already consumed
     * (empty, or shorter than the declared {@code contentLength}) and body
     * parameters are available. A declared {@code Content-Length: 0} is never
     * recovered: the client sent no body, so an injected parameter must not
     * become one. An empty body with no declared length is recovered only when
     * a filter drained the stream before the proxy read it ({@code
     * drainedBeforeRead}), and never for an HTTP/1.x request with neither
     * Content-Length nor Transfer-Encoding: the framing says it has no body.
     */
    static byte[] recoverConsumedBody(
            HttpServletRequest request, byte[] body, long contentLength, boolean drainedBeforeRead) {
        boolean shortRead = contentLength != 0
                && (body.length == 0 || (contentLength > 0 && body.length < contentLength));
        boolean mayBeConsumed = contentLength >= 0
                || (drainedBeforeRead && !MultipartBodySupport.framedBodyless(request, RequestShape.from(request)));
        if (!shortRead || !mayBeConsumed || !isFormUrlEncoded(request)) {
            return body;
        }
        byte[] rebuilt;
        try {
            rebuilt = rebuildFromParameters(request);
        } catch (IllegalStateException unparsable) {
            // Servlet 6.1: what every parameter method throws for a malformed
            // query string or form (Tomcat 10.1 ignores the bad parameter).
            throw new ProxyRejection(HttpStatus.BAD_REQUEST, UNREADABLE_PARAMETERS_MSG);
        }
        return rebuilt.length > body.length ? rebuilt : body;
    }

    /** Re-encode the body (non-query) parameters as a form-urlencoded body. */
    static byte[] rebuildFromParameters(HttpServletRequest request) {
        Charset charset = requestCharset(request);
        Map<String, Integer> queryCounts = queryParameterCounts(request.getQueryString());
        StringBuilder out = new StringBuilder();
        for (Map.Entry<String, String[]> entry : request.getParameterMap().entrySet()) {
            String name = entry.getKey();
            String[] values = entry.getValue();
            for (int i = queryCounts.getOrDefault(name, 0); i < values.length; i++) {
                if (out.length() > 0) {
                    out.append('&');
                }
                out.append(URLEncoder.encode(name, charset))
                        .append('=')
                        .append(URLEncoder.encode(values[i], charset));
            }
        }
        // The encoded form is pure ASCII, so the byte view is charset-independent.
        return out.toString().getBytes(StandardCharsets.US_ASCII);
    }

    static Charset requestCharset(HttpServletRequest request) {
        String encoding = request.getCharacterEncoding();
        if (encoding == null) {
            // POST params are parsed by the container (servlet default
            // ISO-8859-1); PUT/PATCH/DELETE ones only by Spring's
            // FormContentFilter, whose converter defaults to UTF-8.
            return "POST".equalsIgnoreCase(request.getMethod())
                    ? StandardCharsets.ISO_8859_1
                    : StandardCharsets.UTF_8;
        }
        try {
            return Charset.forName(encoding.strip());
        } catch (IllegalArgumentException unsupported) {
            return StandardCharsets.UTF_8;
        }
    }

    /**
     * How many times each parameter name occurs in the query string. Names are
     * decoded as UTF-8: the container decodes the query string with its URI
     * encoding (UTF-8 under Spring Boot's default), not with the request body's
     * charset, and the servlet API does not expose the URI encoding. So a
     * non-ASCII name matches its parameter-map key even on a POST whose body
     * declares no charset ({@link #requestCharset} is ISO-8859-1 there).
     */
    static Map<String, Integer> queryParameterCounts(String query) {
        Map<String, Integer> counts = new HashMap<>();
        if (query == null || query.isEmpty()) {
            return counts;
        }
        for (String pair : query.split("&")) {
            if (pair.isEmpty()) {
                continue;
            }
            int eq = pair.indexOf('=');
            String rawName = eq < 0 ? pair : pair.substring(0, eq);
            counts.merge(decodeName(rawName), 1, Integer::sum);
        }
        return counts;
    }

    private static String decodeName(String rawName) {
        try {
            return URLDecoder.decode(rawName, StandardCharsets.UTF_8);
        } catch (IllegalArgumentException malformed) {
            return rawName;
        }
    }
}
