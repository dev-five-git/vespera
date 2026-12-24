package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;

/**
 * Per-request servlet metadata snapshot for the proxy hot path.
 *
 * <p>Servlet facades may compute/decode method, content length, protocol, and
 * headers lazily. The Spring proxy and smart resolver need the same facts, so
 * capture them once; only a custom resolver finds the immutable shape as a
 * request attribute.
 */
final class RequestShape {

    private static final String ATTRIBUTE = RequestShape.class.getName();

    /** {@link HttpMethods#isSafe} of the request method. */
    final boolean safe;
    final long contentLength;
    final boolean transferEncodingPresent;
    final boolean definitelyBodyless;

    private RequestShape(
            boolean safe,
            long contentLength,
            boolean transferEncodingPresent,
            boolean definitelyBodyless) {
        this.safe = safe;
        this.contentLength = contentLength;
        this.transferEncodingPresent = transferEncodingPresent;
        this.definitelyBodyless = definitelyBodyless;
    }

    static RequestShape capture(HttpServletRequest request) {
        Object existing = request.getAttribute(ATTRIBUTE);
        if (existing instanceof RequestShape shape) {
            return shape;
        }
        RequestShape shape = compute(request);
        request.setAttribute(ATTRIBUTE, shape);
        return shape;
    }

    /**
     * The shape stored by {@link #capture}, else a fresh one that is NOT stored:
     * the proxy's built-in-resolver path passes its shape along directly, so
     * only a custom {@link DispatchModeResolver} pays the request-attribute
     * write (and, on Tomcat, the attribute-listener notification it triggers).
     */
    static RequestShape from(HttpServletRequest request) {
        Object existing = request.getAttribute(ATTRIBUTE);
        return existing instanceof RequestShape shape ? shape : compute(request);
    }

    /**
     * A fresh shape, without looking for a stored one: the proxy's
     * built-in-resolver path, where nothing ever stores one ({@link #capture}
     * runs only for a custom resolver).
     */
    static RequestShape fresh(HttpServletRequest request) {
        return compute(request);
    }

    private static RequestShape compute(HttpServletRequest request) {
        boolean safe = HttpMethods.isSafe(request.getMethod());
        long contentLength = request.getContentLengthLong();
        boolean transferEncodingPresent = request.getHeader("Transfer-Encoding") != null;
        return new RequestShape(safe, contentLength, transferEncodingPresent,
                definitelyBodyless(request, safe, contentLength, transferEncodingPresent));
    }

    static boolean definitelyBodyless(HttpServletRequest request) {
        return from(request).definitelyBodyless;
    }

    private static boolean definitelyBodyless(
            HttpServletRequest request,
            boolean safe,
            long contentLength,
            boolean transferEncodingPresent) {
        if (transferEncodingPresent) {
            return false;
        }
        if (contentLength == 0) {
            return true;
        }
        if (contentLength > 0) {
            return false;
        }
        boolean http1 = isHttp1(request);
        if (!safe) {
            // HTTP/1.x framing rules a body out for every method (RFC 9112
            // 6.3): the DELETE of a browser's fetch, curl or axios. The stream
            // is asked as well: a filter that replaces the body (request
            // decompression) hides the lengths of the original, and that body
            // is read as one of unknown length. Not for HTTP/2, where a body
            // that something already consumed looks the same as none.
            return http1 && inputFinished(request);
        }
        if (http1) {
            // HTTP/1.x framing: no Content-Length and no Transfer-Encoding = no body.
            return true;
        }
        // HTTP/2 / HTTP/3 frame the body themselves, so a GET carries no
        // Content-Length either way. Ask the container whether the request
        // stream already ended (END_STREAM on the HEADERS frame): safe here —
        // only the proxy, which reads the body through getInputStream() itself,
        // classifies requests, and a safe method has no form body for
        // getParameter() to parse. A container that cannot tell yet answers
        // false: the request is then treated as possibly having a body, as before.
        return inputFinished(request);
    }

    /** Whether the request came over HTTP/1.x, which frames a body by its header fields alone. */
    static boolean isHttp1(HttpServletRequest request) {
        String protocol = request.getProtocol();
        return protocol != null && protocol.regionMatches(true, 0, "HTTP/1.", 0, 7);
    }

    static boolean inputFinished(HttpServletRequest request) {
        try {
            return request.getInputStream().isFinished();
        } catch (java.io.IOException | RuntimeException unknown) {
            // getReader() already used (IllegalStateException), an I/O error,
            // or a container without the Servlet 3.1 non-blocking API.
            return false;
        }
    }
}
