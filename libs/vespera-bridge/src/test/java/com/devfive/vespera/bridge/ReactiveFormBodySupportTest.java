package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.io.IOException;
import java.net.URI;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.HttpCookie;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.server.RequestPath;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.util.MultiValueMap;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.Exceptions;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;

class ReactiveFormBodySupportTest {

    /** The body a filter drained, as the proxy reads it. */
    private static final byte[] DRAINED = new byte[0];

    /** A form exchange whose cached form read ({@code getFormData()}) fails with {@code failure}. */
    private static ServerWebExchange formReadFails(Throwable failure) {
        ServerWebExchange base = MockServerWebExchange.from(
                MockServerHttpRequest.post("/form")
                        .contentType(MediaType.APPLICATION_FORM_URLENCODED)
                        .body("a=1&b=2"));
        return new ServerWebExchangeDecorator(base) {
            @Override
            public Mono<MultiValueMap<String, String>> getFormData() {
                return Mono.error(failure);
            }
        };
    }

    /** A form exchange whose cached form read completes empty: nothing was cached for the drained body. */
    private static ServerWebExchange formReadIsEmpty() {
        ServerWebExchange base = MockServerWebExchange.from(
                MockServerHttpRequest.post("/form")
                        .contentType(MediaType.APPLICATION_FORM_URLENCODED)
                        .body("a=1&b=2"));
        return new ServerWebExchangeDecorator(base) {
            @Override
            public Mono<MultiValueMap<String, String>> getFormData() {
                return Mono.empty();
            }
        };
    }

    /**
     * reactor-netty refuses the second read of a body no form parse cached: the
     * body was consumed server-side, so the proxy answers 500, never the empty
     * body (which Rust would read as a complete request) and never a 400.
     */
    @Test
    void aDrainedBodyWithNoCachedFormAnswers500() {
        ServerWebExchange exchange =
                formReadFails(new IllegalStateException("Rejecting additional inbound receiver"));

        ResponseStatusException thrown = assertThrows(ResponseStatusException.class,
                () -> ReactiveFormBodySupport.recoverConsumedBody(exchange, DRAINED, 7).block());

        assertEquals(HttpStatus.INTERNAL_SERVER_ERROR, thrown.getStatusCode());
        assertEquals(ReactiveFormBodySupport.FORM_CONSUMED_MSG, thrown.getReason());
    }

    /** Spring's cached form read completing empty for a short body: the same server-side consumption. */
    @Test
    void aShortFormBodyWithNothingCachedAnswers500() {
        ServerWebExchange exchange = formReadIsEmpty();

        ResponseStatusException thrown = assertThrows(ResponseStatusException.class,
                () -> ReactiveFormBodySupport.recoverConsumedBody(exchange, DRAINED, 7).block());

        assertEquals(HttpStatus.INTERNAL_SERVER_ERROR, thrown.getStatusCode());
        assertEquals(ReactiveFormBodySupport.FORM_CONSUMED_MSG, thrown.getReason());
    }

    /** An unknown length (-1) that came back empty is a legitimate empty body: forwarded as it came. */
    @Test
    void anEmptyBodyOfUnknownLengthIsForwardedAsItCame() {
        byte[] body = ReactiveFormBodySupport.recoverConsumedBody(formReadIsEmpty(), DRAINED, -1).block();

        assertArrayEquals(DRAINED, body);
    }

    @Test
    void anIllegalStateExceptionThatIsNotTheSecondReadRejectionPropagates() {
        // Only reactor-netty's rejection means "no cached form"; any other
        // IllegalStateException is a real failure and must not forward the drained body.
        IllegalStateException boom = new IllegalStateException("boom");
        ServerWebExchange exchange = formReadFails(boom);

        RuntimeException thrown = assertThrows(
                RuntimeException.class,
                () -> ReactiveFormBodySupport.recoverConsumedBody(exchange, DRAINED, 7).block());

        assertSame(boom, Exceptions.unwrap(thrown));
    }

    /** A multipart exchange; the body read itself is not exercised by these tests. */
    private static ServerWebExchange multipartExchange() {
        return MockServerWebExchange.from(
                MockServerHttpRequest.post("/upload")
                        .contentType(MediaType.MULTIPART_FORM_DATA)
                        .body("--x--"));
    }

    @Test
    void aMultipartSecondReadRejectionIsTheConsumedBody() {
        // reactor-netty rejects the second read of a multipart body a filter drained:
        // that is the consumed-body case, answered as an empty body (the 500 comes later).
        byte[] body = ReactiveFormBodySupport.secondMultipartRead(
                multipartExchange(), new IllegalStateException("Rejecting additional inbound receiver"))
                .block();

        assertArrayEquals(VesperaWireCodec.EMPTY_BODY, body);
    }

    @Test
    void anOtherIllegalStateExceptionOnAMultipartReadPropagates() {
        // Any other IllegalStateException on a multipart request is a real read failure:
        // it must not be turned into an empty body (and so into a misleading consumed-body 500).
        IllegalStateException boom = new IllegalStateException("boom");

        RuntimeException thrown = assertThrows(
                RuntimeException.class,
                () -> ReactiveFormBodySupport.secondMultipartRead(multipartExchange(), boom).block());

        assertSame(boom, Exceptions.unwrap(thrown));
    }

    @Test
    void aSecondReadRejectionOnANonMultipartRequestPropagates() {
        // The rejection only means "consumed multipart body" for a multipart request.
        IllegalStateException rejected = new IllegalStateException("Rejecting additional inbound receiver");
        ServerWebExchange form = formReadFails(rejected);

        RuntimeException thrown = assertThrows(
                RuntimeException.class,
                () -> ReactiveFormBodySupport.secondMultipartRead(form, rejected).block());

        assertSame(rejected, Exceptions.unwrap(thrown));
    }

    @Test
    void aFormReadFailureOtherThanAConsumedBodyPropagates() {
        // A read error is not "nothing to recover": forwarding the truncated body would
        // hand Rust a silently shortened form, so the failure must reach the caller.
        IOException reset = new IOException("connection reset");
        ServerWebExchange exchange = formReadFails(reset);

        RuntimeException thrown = assertThrows(
                RuntimeException.class,
                () -> ReactiveFormBodySupport.recoverConsumedBody(exchange, DRAINED, 7).block());

        assertSame(reset, Exceptions.unwrap(thrown));
    }

    /**
     * A request that is not a decorator (so the protocol probe reaches it) and counts how often
     * the reflective protocol probe calls {@code getNativeRequest()}; it has no native request.
     */
    public static final class CountingNativeRequest implements ServerHttpRequest {
        private final ServerHttpRequest base;
        final AtomicInteger nativeRequestCalls = new AtomicInteger();

        CountingNativeRequest(ServerHttpRequest base) {
            this.base = base;
        }

        public <T> T getNativeRequest() {
            nativeRequestCalls.incrementAndGet();
            return null;
        }

        @Override public String getId() { return base.getId(); }
        @Override public RequestPath getPath() { return base.getPath(); }
        @Override public MultiValueMap<String, String> getQueryParams() { return base.getQueryParams(); }
        @Override public MultiValueMap<String, HttpCookie> getCookies() { return base.getCookies(); }
        @Override public HttpMethod getMethod() { return base.getMethod(); }
        @Override public URI getURI() { return base.getURI(); }
        @Override public Map<String, Object> getAttributes() { return base.getAttributes(); }
        @Override public HttpHeaders getHeaders() { return base.getHeaders(); }
        @Override public Flux<DataBuffer> getBody() { return base.getBody(); }
    }

    private static ServerWebExchange exchangeOf(CountingNativeRequest request) {
        ServerWebExchange base = MockServerWebExchange.from(MockServerHttpRequest.get("/x"));
        return new ServerWebExchangeDecorator(base) {
            @Override
            public ServerHttpRequest getRequest() {
                return request;
            }

            @Override
            public Mono<MultiValueMap<String, String>> getFormData() {
                return Mono.empty();
            }
        };
    }

    /**
     * A length-less, bodyless GET without a form Content-Type (every WebFlux GET) is a short
     * read, but only a form body can be recovered, so the reflective protocol probe never runs.
     */
    @Test
    void aBodylessNonFormGetNeverProbesTheNativeRequest() {
        CountingNativeRequest get = new CountingNativeRequest(MockServerHttpRequest.get("/x").build());

        byte[] body = ReactiveFormBodySupport.recoverConsumedBody(exchangeOf(get), DRAINED, -1).block();

        assertSame(DRAINED, body);
        assertEquals(0, get.nativeRequestCalls.get());
    }

    /** The control: a short length-less form body does probe the protocol, once per request. */
    @Test
    void aLengthlessFormBodyProbesTheNativeRequestOncePerRequest() {
        for (int i = 0; i < 2; i++) {
            CountingNativeRequest form = new CountingNativeRequest(MockServerHttpRequest.post("/x")
                    .contentType(MediaType.APPLICATION_FORM_URLENCODED).build());

            byte[] body = ReactiveFormBodySupport.recoverConsumedBody(exchangeOf(form), DRAINED, -1).block();

            assertArrayEquals(DRAINED, body);
            assertEquals(1, form.nativeRequestCalls.get());
        }
    }
}
