package com.devfive.vespera.bridge;

import jakarta.servlet.ServletException;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.http.HttpServletRequest;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpStatus;
import org.springframework.web.server.ResponseStatusException;

import java.io.IOException;
import java.io.InputStream;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Detects a {@code multipart/*} request body the servlet stack consumed
 * before the proxy could forward it.
 *
 * <p>A multipart body is parsed into temp-file parts by
 * {@code HttpServletRequest#getParts()} — called by a {@code MultipartResolver}
 * the {@link VesperaProxyMultipartResolver} does not wrap, Spring's
 * {@code MultipartFilter}, or any {@code getParameter()} call (the container
 * parses multipart bodies for request parameters too). The servlet stream is
 * then drained, and Rust would receive an empty body under the original
 * {@code Content-Type}.
 *
 * <p>Unlike a url-encoded form ({@link FormBodySupport}), the raw body cannot
 * be rebuilt faithfully: preamble, part-header spelling and order, transfer
 * encodings and parts a size limit rejected are lost, and re-serialising
 * large files would buffer them. So the proxy fails loudly instead — a
 * {@code 500} with {@link #CONSUMED_MSG} and a one-time WARN naming the fix —
 * rather than handing the Rust {@code Multipart} extractor an empty body.
 */
final class MultipartBodySupport {

    private static final Logger log = LoggerFactory.getLogger(MultipartBodySupport.class);

    /** Body of the proxy's {@code 500} for a consumed multipart body. */
    static final String CONSUMED_MSG = "vespera: the multipart request body was consumed before the proxy "
            + "could forward it (MultipartResolver / MultipartFilter / getParts() / getParameter())";

    private static final String MULTIPART = "multipart/";

    /**
     * The shortest multipart body there is ({@code --b--}). Fewer bytes than that are none: at
     * most the line break behind the last delimiter, which a parser may leave in the stream.
     */
    private static final int SHORTEST_BODY = 5;

    private static final AtomicBoolean WARNED = new AtomicBoolean();

    private MultipartBodySupport() {}

    /** Whether the request declares a {@code multipart/*} body. */
    static boolean isMultipart(HttpServletRequest request) {
        String contentType = request.getContentType();
        return contentType != null
                && contentType.strip().regionMatches(true, 0, MULTIPART, 0, MULTIPART.length());
    }

    /**
     * Buffered modes: reject a multipart {@code body} that came back empty
     * although the request declares one (or shorter than its
     * {@code Content-Length}).
     */
    static void rejectIfConsumed(HttpServletRequest request, RequestShape shape, byte[] body) {
        if (shape.definitelyBodyless || shape.contentLength == 0 || !isMultipart(request)
                || framedBodyless(request, shape)) {
            return;
        }
        boolean shortRead = body.length == 0
                || (shape.contentLength > 0 && body.length < shape.contentLength);
        if (shortRead) {
            throw consumed(request);
        }
    }

    /**
     * Buffered modes, with the servlet stream's state from before the read: an
     * unknown-length (chunked) body whose stream had not ended before the proxy read
     * it is the client's own, even when it is empty, unless the container holds the
     * parts it parsed from it: a parser stops at the last delimiter, before the last
     * chunk, and the stream has not ended there either. A drained stream, or a declared
     * length the body falls short of, is rejected whatever the parts say.
     */
    static void rejectIfConsumed(HttpServletRequest request, RequestShape shape, byte[] body,
            boolean drainedBeforeRead) {
        if (shape.contentLength < 0 && !drainedBeforeRead) {
            if (body.length < SHORTEST_BODY && !shape.definitelyBodyless && isMultipart(request)
                    && parsedIntoParts(request)) {
                throw consumed(request);
            }
            return;
        }
        rejectIfConsumed(request, shape, body);
    }

    /**
     * Whether the container holds parts of a request whose body the proxy just read to its end
     * without finding one: it parsed the body into them before.
     */
    private static boolean parsedIntoParts(HttpServletRequest request) {
        try {
            return !request.getParts().isEmpty();
        } catch (IOException | ServletException | RuntimeException nothingParsed) {
            return false;
        }
    }

    /**
     * Bidirectional streaming: reject a multipart request whose servlet
     * stream is already finished before the proxy read a byte
     * ({@link ServletInputStream#isFinished()}: no blocking read, no
     * {@code 100-continue} side effect).
     */
    static void rejectIfConsumed(HttpServletRequest request, RequestShape shape, InputStream in) {
        if (shape.definitelyBodyless || shape.contentLength == 0 || !isMultipart(request)
                || framedBodyless(request, shape) || !(in instanceof ServletInputStream servlet)) {
            return;
        }
        boolean finished;
        try {
            finished = servlet.isFinished();
        } catch (RuntimeException unsupported) {
            // A wrapper that does not implement isFinished: cannot tell, forward as-is.
            return;
        }
        if (finished) {
            throw consumed(request);
        }
    }

    /**
     * Bidirectional streaming, after {@link #rejectIfConsumed(HttpServletRequest, RequestShape, InputStream)}:
     * the stream to hand to Rust. A multipart body of undeclared length may be a consumed one
     * although its stream has not ended yet (see the buffered check above), and asking earlier
     * would block, or send the client a {@code 100-continue}: that body gets a {@link Watched}
     * stream, every other one {@code in} itself.
     */
    static InputStream watch(HttpServletRequest request, RequestShape shape, InputStream in) {
        return shape.contentLength < 0 && !shape.definitelyBodyless && isMultipart(request)
                ? new Watched(request, in) : in;
    }

    /** The {@code 500} for a body that {@link #watch} found consumed while Rust read it, else {@code null}. */
    static ResponseStatusException consumedWhileRead(InputStream body) {
        return body instanceof Watched watched ? watched.consumed : null;
    }

    /** Fails the read that ends a consumed body, instead of ending an empty one. */
    private static final class Watched extends InputStream {
        private final HttpServletRequest request;
        private final InputStream in;
        private long read;
        /** Written by the thread that reads the body, read once the native call returned. */
        private volatile ResponseStatusException consumed;

        Watched(HttpServletRequest request, InputStream in) {
            this.request = request;
            this.in = in;
        }

        @Override
        public int read() throws IOException {
            int value = in.read();
            count(value < 0 ? -1 : 1);
            return value;
        }

        @Override
        public int read(byte[] b, int off, int len) throws IOException {
            return count(in.read(b, off, len));
        }

        private int count(int count) throws IOException {
            if (count >= 0) {
                read += count;
            } else if (read < SHORTEST_BODY && (consumed != null || parsedIntoParts(request))) {
                if (consumed == null) {
                    consumed = MultipartBodySupport.consumed(request);
                }
                throw new IOException(CONSUMED_MSG);
            }
            return count;
        }

        @Override
        public int available() throws IOException {
            return in.available();
        }

        @Override
        public void close() throws IOException {
            in.close();
        }
    }

    /**
     * A request with neither {@code Content-Length} nor {@code Transfer-Encoding}
     * has no body under HTTP/1.x framing, for every method (RFC 9112 6.3). An
     * empty body is then the real one and is forwarded as-is: a body the
     * container could have consumed must exist first, and the framing rules out
     * one. Only HTTP/1.x qualifies. HTTP/2 ends a body with END_STREAM, which
     * looks the same as a stream a container already drained, so that case keeps
     * the 500.
     */
    static boolean framedBodyless(HttpServletRequest request, RequestShape shape) {
        if (shape.contentLength >= 0 || shape.transferEncodingPresent) {
            return false;
        }
        String protocol = request.getProtocol();
        return protocol != null && protocol.regionMatches(true, 0, "HTTP/1.", 0, 7);
    }

    private static ResponseStatusException consumed(HttpServletRequest request) {
        String hint = "{} {}: multipart body was already consumed (parsed into parts) before the vespera "
                + "proxy ran, so it cannot be forwarded to Rust; answering 500. The autoconfigured "
                + "VesperaProxyMultipartResolver keeps the DispatcherServlet from parsing proxied requests "
                + "(vespera.bridge.multipart-passthrough, default true) - check for a MultipartFilter, a "
                + "filter calling getParts()/getParameter() (e.g. CsrfFilter without the token header) or a "
                + "@RequestMapping 'params' condition, and exclude the proxied paths from it.";
        if (WARNED.compareAndSet(false, true)) {
            log.warn(hint, request.getMethod(), request.getRequestURI());
        } else if (log.isDebugEnabled()) {
            log.debug(hint, request.getMethod(), request.getRequestURI());
        }
        return new ResponseStatusException(HttpStatus.INTERNAL_SERVER_ERROR, CONSUMED_MSG);
    }
}
