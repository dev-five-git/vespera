package com.devfive.vespera.bridge;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.InvalidMediaTypeException;
import org.springframework.http.MediaType;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import org.springframework.util.MultiValueMap;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.publisher.Mono;

import java.lang.reflect.Method;
import java.net.URLEncoder;
import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * The WebFlux counterpart of {@link FormBodySupport}: recovers an
 * {@code application/x-www-form-urlencoded} request body that a
 * {@code WebFilter} consumed before the proxy could read it.
 *
 * <p>{@link ServerWebExchange#getFormData()} reads the request body once and
 * caches the parsed form — Spring Security's {@code CsrfWebFilter} calls it
 * for every unsafe form request to look for the {@code _csrf} parameter. On
 * reactor-netty the body cannot be read a second time, so the proxy would
 * forward an empty body to Rust. The cached form survives, so the body is
 * rebuilt from it, re-encoded in the charset it was decoded with (the
 * {@code Content-Type} charset, else UTF-8 — Spring's
 * {@code FormHttpMessageReader} default).
 *
 * <p>Parameter order is preserved per name and by first appearance of each
 * name; interleaving across names ({@code a=1&b=2&a=3}) cannot be recovered
 * and comes back grouped ({@code a=1&a=3&b=2}).
 */
final class ReactiveFormBodySupport {

    private ReactiveFormBodySupport() {}

    /** The form content type, or {@code null} when the request is not a form-urlencoded body. */
    static MediaType formContentType(ServerWebExchange exchange) {
        MediaType contentType;
        try {
            contentType = exchange.getRequest().getHeaders().getContentType();
        } catch (InvalidMediaTypeException malformed) {
            return null;
        }
        return contentType != null
                && "application".equalsIgnoreCase(contentType.getType())
                && "x-www-form-urlencoded".equalsIgnoreCase(contentType.getSubtype())
                ? contentType : null;
    }

    /**
     * The form's {@code charset} parameter, or UTF-8 when it is absent or names a charset the
     * JVM does not know. The servlet twin ({@code FormBodySupport.requestCharset}) falls back the
     * same way; {@code MediaType.getCharset()} throws on an unknown name, which would otherwise
     * end the request as a generic {@code 500}.
     */
    static Charset formCharset(MediaType form) {
        try {
            return form.getCharset() != null ? form.getCharset() : StandardCharsets.UTF_8;
        } catch (IllegalArgumentException unsupported) {
            return StandardCharsets.UTF_8;
        }
    }

    /**
     * {@code body}, or — for a form body that came back short (empty, or
     * shorter than the declared {@code contentLength}; {@code -1} = unknown,
     * {@code 0} = declared empty, never recovered) — the body rebuilt
     * from {@link ServerWebExchange#getFormData()} when that is longer.
     * When no longer form can be rebuilt, a short body with a declared
     * {@code contentLength > 0} fails with a proxy {@code 500} (the body
     * was consumed server-side, {@link #FORM_CONSUMED_MSG}); an unknown or
     * zero length is forwarded as it came. An HTTP/1.x request with neither Content-Length nor
     * Transfer-Encoding has no body (RFC 9112 6.3), so an empty one is never rebuilt.
     */
    static Mono<byte[]> recoverConsumedBody(ServerWebExchange exchange, byte[] body, long contentLength) {
        boolean shortRead = contentLength != 0
                && (body.length == 0 || (contentLength > 0 && body.length < contentLength));
        // The cheap header check first: framedBodyless reads the protocol reflectively, and
        // every length-less GET is a short read, so it only runs for a short form body.
        MediaType form = shortRead ? formContentType(exchange) : null;
        if (form != null && framedBodyless(exchange, contentLength)) {
            form = null;
        }
        if (form == null) {
            return Mono.just(body);
        }
        Charset charset = formCharset(form);
        return exchange.getFormData()
                .map(data -> encode(data, charset))
                .filter(rebuilt -> rebuilt.length > body.length)
                // Nothing recoverable for a body that came back short (no cached form, or an empty
                // one): a filter drained it without parsing it as a form. reactor-netty rejects the
                // second read of such a body outright, the same outcome. Either way the body was
                // consumed server-side, not by the client, so it is a proxy 500 with a WARN, never
                // a 400 blaming the client's short body and never an empty forward. An unknown
                // length (-1) that is empty is a legitimate empty body and is forwarded as it came.
                .switchIfEmpty(Mono.defer(() -> contentLength > 0 ? formConsumed(exchange) : Mono.just(body)))
                // Any other failure is a real read or parse error and propagates instead of
                // forwarding a truncated body.
                .onErrorResume(ReactiveFormBodySupport::isSecondReadRejection,
                        noCachedForm -> contentLength > 0 ? formConsumed(exchange) : Mono.just(body));
    }

    private static Mono<byte[]> formConsumed(ServerWebExchange exchange) {
        return Mono.error(bodyConsumed(exchange, FORM_CONSUMED_HINT, FORM_CONSUMED_WARNED, FORM_CONSUMED_MSG));
    }

    /** Body of the proxy's {@code 500} for a form body a filter drained without caching its form data. */
    static final String FORM_CONSUMED_MSG = "vespera: the form request body was consumed before the proxy could "
            + "forward it (a WebFilter drained it without exchange.getFormData())";

    private static final String FORM_CONSUMED_HINT = "{} {}: form body was already consumed by a WebFilter before "
            + "the vespera proxy ran, and no form data is cached to rebuild it, so it cannot be forwarded to Rust; "
            + "answering 500. Check for a WebFilter reading the request body and exclude the proxied paths from it.";

    /** One-time WARN latch; package-private so a test can re-arm it. */
    static final AtomicBoolean FORM_CONSUMED_WARNED = new AtomicBoolean();

    /** The message of reactor-netty's second-read rejection (see {@link #multipartConsumed}). */
    private static final String SECOND_READ_REJECTED = "Rejecting additional inbound receiver";

    private static boolean isSecondReadRejection(Throwable failure) {
        return failure instanceof IllegalStateException
                && failure.getMessage() != null
                && failure.getMessage().contains(SECOND_READ_REJECTED);
    }

    /** Body of the proxy's {@code 500} for a consumed multipart body (WebFlux). */
    static final String MULTIPART_CONSUMED_MSG = "vespera: the multipart request body was consumed before the "
            + "proxy could forward it (exchange.getMultipartData() in a WebFilter)";

    private static final Logger log = LoggerFactory.getLogger(ReactiveFormBodySupport.class);

    private static final AtomicBoolean MULTIPART_WARNED = new AtomicBoolean();

    /**
     * {@code body}, unless the request declares a {@code multipart/*} body
     * that came back shorter than its declared {@code contentLength} (an
     * unknown-length chunked body is never inferred consumed): a {@code WebFilter}
     * consumed it through {@code exchange.getMultipartData()} (Spring
     * Security's {@code ServerCsrfTokenRequestAttributeHandler} with
     * {@code setTokenFromMultipartDataEnabled(true)}). Unlike a form, the raw
     * multipart body cannot be rebuilt faithfully, so — like the servlet
     * proxy ({@link MultipartBodySupport}) — this throws a {@code 500} with a
     * one-time WARN instead of forwarding an empty body to Rust.
     */
    static byte[] rejectConsumedMultipart(ServerWebExchange exchange, byte[] body, long contentLength) {
        // Only a declared length the body falls short of is inferred as consumed. An
        // unknown-length (chunked) empty body is forwarded, as recoverConsumedBody does
        // for forms: nothing tells it apart from the client's own empty body here. The
        // cost, when a filter consumed a chunked multipart body, is that Rust sees an
        // empty multipart body and answers its own 4xx, not the proxy 500.
        boolean shortRead = contentLength > 0 && body.length < contentLength;
        if (!shortRead || !isMultipart(exchange) || framedBodyless(exchange, contentLength)) {
            return body;
        }
        throw bodyConsumed(exchange, MULTIPART_CONSUMED_HINT, MULTIPART_WARNED, MULTIPART_CONSUMED_MSG);
    }

    private static final String MULTIPART_CONSUMED_HINT = "{} {}: multipart body was already consumed "
            + "(exchange.getMultipartData()) before the vespera proxy ran, so it cannot be forwarded to Rust; "
            + "answering 500. Check for a WebFilter reading multipart data (e.g. a CSRF token handler with "
            + "setTokenFromMultipartDataEnabled(true)) and exclude the proxied paths from it.";

    /** The one-time WARN (DEBUG afterwards) for a request body a filter consumed, and the proxy's {@code 500}. */
    private static ResponseStatusException bodyConsumed(
            ServerWebExchange exchange, String hint, AtomicBoolean warned, String message) {
        String method = exchange.getRequest().getMethod().name();
        String path = exchange.getRequest().getPath().value();
        if (warned.compareAndSet(false, true)) {
            log.warn(hint, method, path);
        } else if (log.isDebugEnabled()) {
            log.debug(hint, method, path);
        }
        return new ResponseStatusException(HttpStatus.INTERNAL_SERVER_ERROR, message);
    }

    /**
     * Whether a failed body read is the consumed body of a multipart request:
     * reactor-netty refuses a second read of a body a filter already drained
     * ({@code IllegalStateException: Rejecting additional inbound receiver}).
     * It is then taken as empty, which {@link #rejectConsumedMultipart}
     * answers; any other failure (another {@code IllegalStateException}, or the
     * rejection on a non-multipart request) stands.
     */
    static boolean multipartConsumed(ServerWebExchange exchange, Throwable failure) {
        return isSecondReadRejection(failure) && isMultipart(exchange);
    }

    private static boolean isMultipart(ServerWebExchange exchange) {
        String contentType = exchange.getRequest().getHeaders().getFirst(HttpHeaders.CONTENT_TYPE);
        return contentType != null && contentType.strip().regionMatches(true, 0, "multipart/", 0, 10);
    }

    /**
     * The WebFlux twin of {@link MultipartBodySupport#framedBodyless}: no
     * {@code Content-Length} and no {@code Transfer-Encoding} on an HTTP/1.x
     * request means no body (RFC 9112 6.3), so an empty body is forwarded.
     * ServerHttpRequest does not expose the protocol, so it is read from the
     * native request (reactor-netty's {@code version()}, reflectively, so the
     * bridge keeps no reactor-netty compile dependency); an unknown protocol
     * keeps the 500, as HTTP/2 does.
     */
    private static boolean framedBodyless(ServerWebExchange exchange, long contentLength) {
        if (contentLength >= 0 || exchange.getRequest().getHeaders().getFirst(HttpHeaders.TRANSFER_ENCODING) != null) {
            return false;
        }
        return reactorHttpVersion(exchange.getRequest()).startsWith("HTTP/1.");
    }

    /**
     * Whether a request provably has no body without reading it: {@code Content-Length: 0},
     * or neither {@code Content-Length} nor {@code Transfer-Encoding} on HTTP/1.x
     * (RFC 9112 6.3) — for a safe method ({@code GET} / {@code HEAD} / {@code OPTIONS}, the
     * servlet {@code RequestShape} rule), and for any other one only when the request is the
     * server's own object ({@link ReactorNettyRequest#isReceived}): a filter that replaces a
     * body often just drops its length, so the headers of a decorated or mutated request
     * prove nothing. An HTTP/2 or unknown-protocol request without a length may still carry
     * DATA frames, so it is read as before (the servlet proxy asks its container whether the
     * stream ended; WebFlux cannot).
     */
    static boolean definitelyBodyless(ServerHttpRequest request, String method, long contentLength) {
        if (contentLength == 0) {
            return true;
        }
        return contentLength < 0
                && (HttpMethods.isSafe(method) || ReactorNettyRequest.isReceived(request))
                && request.getHeaders().getFirst(VesperaReactiveProxyHandler.TRANSFER_ENCODING_LOWER) == null
                && reactorHttpVersion(request).startsWith("HTTP/1.");
    }

    /**
     * The protocol text reactor-netty reports for {@code request} (for example
     * {@code HTTP/1.1}), or {@code ""} when it cannot be read: the decorators are
     * unwrapped to the reactor request, whose {@code getNativeRequest()} and the
     * native {@code version()} are called reflectively.
     */
    private static String reactorHttpVersion(ServerHttpRequest request) {
        try {
            ServerHttpRequest inner = request;
            while (inner instanceof ServerHttpRequestDecorator decorator) {
                inner = decorator.getDelegate();
            }
            Object nativeRequest = invokeNoArg(inner, NATIVE_REQUEST);
            if (nativeRequest == null) {
                return "";
            }
            Object version = invokeNoArg(nativeRequest, VERSION);
            return version == null ? "" : String.valueOf(version);
        } catch (ReflectiveOperationException | RuntimeException unknown) {
            return "";
        }
    }

    /** {@code getNativeRequest()} per request class, looked up once (absent → {@code ""}). */
    private static final ClassValue<Optional<Method>> NATIVE_REQUEST = noArgMethod("getNativeRequest");

    /** {@code version()} per native request class, looked up once (absent → {@code ""}). */
    private static final ClassValue<Optional<Method>> VERSION = noArgMethod("version");

    /**
     * A per-class cache of the public no-arg method {@code name}, made accessible; empty when
     * the class has none or it cannot be made accessible (for example in a native image
     * without reflection metadata), which {@link #reactorHttpVersion} reads as an unknown
     * protocol, as an uncached failed lookup did.
     */
    private static ClassValue<Optional<Method>> noArgMethod(String name) {
        return new ClassValue<>() {
            @Override
            protected Optional<Method> computeValue(Class<?> type) {
                try {
                    Method method = type.getMethod(name);
                    method.setAccessible(true);
                    return Optional.of(method);
                } catch (ReflectiveOperationException | RuntimeException unavailable) {
                    return Optional.empty();
                }
            }
        };
    }

    /** {@code null} — read as an unknown protocol — when the cached lookup found no method. */
    /** Shared empty argument array (a bare varargs call allocates one per invocation). */
    private static final Object[] NO_ARGS = new Object[0];

    private static Object invokeNoArg(Object target, ClassValue<Optional<Method>> lookup)
            throws ReflectiveOperationException {
        Method method = lookup.get(target.getClass()).orElse(null);
        return method == null ? null : method.invoke(target, NO_ARGS);
    }

    /** Re-encode {@code form} as an {@code application/x-www-form-urlencoded} body. */
    static byte[] encode(MultiValueMap<String, String> form, Charset charset) {
        StringBuilder out = new StringBuilder();
        for (Map.Entry<String, List<String>> entry : form.entrySet()) {
            String name = URLEncoder.encode(entry.getKey(), charset);
            for (String value : entry.getValue()) {
                if (out.length() > 0) {
                    out.append('&');
                }
                out.append(name);
                if (value != null) {
                    out.append('=').append(URLEncoder.encode(value, charset));
                }
            }
        }
        // The encoded form is pure ASCII, so the byte view is charset-independent.
        return out.toString().getBytes(StandardCharsets.US_ASCII);
    }
}
