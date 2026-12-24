package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.asyncDispatch;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.request;

import jakarta.servlet.DispatcherType;
import jakarta.servlet.Filter;
import jakarta.servlet.http.HttpServletResponse;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.core.MethodParameter;
import org.springframework.http.HttpMethod;
import org.springframework.http.MediaType;
import org.springframework.http.converter.HttpMessageConverter;
import org.springframework.http.server.ServerHttpRequest;
import org.springframework.http.server.ServerHttpResponse;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.test.web.servlet.MockMvc;
import org.springframework.test.web.servlet.MvcResult;
import org.springframework.test.web.servlet.request.MockHttpServletRequestBuilder;
import org.springframework.test.web.servlet.setup.MockMvcBuilders;
import org.springframework.web.bind.annotation.ControllerAdvice;
import org.springframework.web.servlet.mvc.method.annotation.ResponseBodyAdvice;

/**
 * An {@code ASYNC} request through Spring MVC's whole pipeline (the
 * {@code DispatcherServlet}, its async dispatch, message converters and body
 * advices) must get what the other modes send: the headers of filters and of
 * Rust side by side, whatever the request accepts and whatever body advices the
 * application registers. Only the native call is replaced ({@link ProxyNatives}).
 */
class AsyncAnswerTest {

    static byte[] wire(int status, String headers, String body) {
        byte[] head = ("{\"v\":1,\"status\":" + status + ",\"headers\":" + headers + ",\"metadata\":{}}")
                .getBytes(StandardCharsets.UTF_8);
        byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + head.length + bytes.length)
                .putInt(head.length).put(head).put(bytes).array();
    }

    /** The real proxy in {@code ASYNC} mode; {@code answer} is what Rust returns ({@code null}: the call fails). */
    static VesperaProxyController proxy(byte[] answer) {
        ProxyNatives natives = new ProxyNatives() {
            @Override
            public byte[] sync(byte[] wire, boolean virtual) {
                throw new AssertionError("not a SYNC request");
            }

            @Override
            public CompletableFuture<byte[]> async(byte[] wire) {
                return answer != null ? CompletableFuture.completedFuture(answer)
                        : CompletableFuture.failedFuture(new IllegalStateException("scripted"));
            }

            @Override
            public void stream(byte[] wire, Consumer<byte[]> header, OutputStream body) {
                throw new AssertionError("not a STREAMING request");
            }

            @Override
            public void streamBoth(byte[] wire, Consumer<byte[]> header, InputStream request, OutputStream body) {
                throw new AssertionError("not a BIDIRECTIONAL_STREAMING request");
            }
        };
        return new VesperaProxyController(request -> null, request -> DispatchMode.ASYNC, Runnable::run, 0, 0,
                "X-Request-Id", List.of(), CorsHandling.RUST, null,
                new DirectModeDispatcher(true, (app, method, path, query, headers, body, retry, virtual) -> {
                    throw new AssertionError("not a DIRECT request");
                }), natives, true);
    }

    private static MockHttpServletResponse call(byte[] answer, MockHttpServletRequestBuilder sent, Filter filter,
            Object... advices) throws Exception {
        MockMvc mvc = MockMvcBuilders.standaloneSetup(proxy(answer)).setControllerAdvice(advices)
                .addFilters(filter).build();
        MvcResult started = mvc.perform(sent.header("X-Request-Id", "id-1")).andReturn();
        assertTrue(started.getRequest().isAsyncStarted());
        return mvc.perform(asyncDispatch(started)).andReturn().getResponse();
    }

    private static final Filter NO_FILTER = (request, response, chain) -> chain.doFilter(request, response);

    /** Session, CSRF and remember-me cookies, {@code Vary: Origin}: what filters add before the proxy runs. */
    private static final Filter FILTER = (request, response, chain) -> {
        if (request.getDispatcherType() == DispatcherType.REQUEST) {
            HttpServletResponse http = (HttpServletResponse) response;
            http.addHeader("Set-Cookie", "JSESSIONID=1; Path=/; HttpOnly");
            http.setHeader("Vary", "Origin");
            http.setHeader("X-Frame-Options", "DENY");
            http.setHeader("Access-Control-Allow-Origin", "https://filter.example");
        }
        chain.doFilter(request, response);
    };

    @ParameterizedTest
    @CsvSource({"GET, 200, true", "POST, 201, true", "HEAD, 200, false", "DELETE, 204, false", "GET, 304, false"})
    void aRustHeaderNeverReplacesTheOneAFilterSet(String method, int status, boolean body) throws Exception {
        MockHttpServletResponse response = call(wire(status, "{\"set-cookie\":[\"theme=dark\",\"lang=ko\"],"
                + "\"vary\":\"accept-encoding\",\"access-control-allow-origin\":\"https://rust.example\","
                + "\"content-type\":\"text/plain\"}", body ? "hello" : ""),
                request(HttpMethod.valueOf(method), "/login"), FILTER, new VesperaAsyncResponseBodyAdvice());

        assertEquals(status, response.getStatus());
        assertEquals(List.of("JSESSIONID=1; Path=/; HttpOnly", "theme=dark", "lang=ko"),
                response.getHeaders("Set-Cookie"));
        assertEquals(List.of("Origin", "accept-encoding"), response.getHeaders("Vary"));
        assertEquals(List.of("DENY"), response.getHeaders("X-Frame-Options"));
        // cors=rust: this one is Rust's.
        assertEquals(List.of("https://rust.example"), response.getHeaders("Access-Control-Allow-Origin"));
        assertEquals(List.of("id-1"), response.getHeaders("X-Request-Id"));
        assertEquals("text/plain", response.getContentType());
        assertEquals(body ? "hello" : "", response.getContentAsString());
        assertEquals(body ? "5" : null, response.getHeader("Content-Length"));
    }

    /**
     * What Spring Security's header filter does: once the chain returns it writes its defaults, each only
     * when the response has no such header. An {@code ASYNC} answer is not there yet at that point.
     */
    private static final Filter DEFAULTS = (request, response, chain) -> {
        HttpServletResponse http = (HttpServletResponse) response;
        boolean first = request.getDispatcherType() == DispatcherType.REQUEST;
        if (first) {
            http.setHeader("X-Policy", "filter");
        }
        chain.doFilter(request, response);
        if (first) {
            List.of("Cache-Control: no-store", "Pragma: no-cache", "X-Frame-Options: DENY").forEach(line -> {
                String[] header = line.split(": ");
                if (!http.containsHeader(header[0])) {
                    http.setHeader(header[0], header[1]);
                }
            });
            http.addHeader("Set-Cookie", "SESSION=2");
            http.addHeader("Vary", "Cookie");
        }
    };

    @Test
    void aDefaultWrittenBeforeTheAnswerGivesWayToRusts() throws Exception {
        MockHttpServletResponse response = call(wire(200, "{\"cache-control\":[\"public\",\"max-age=60\"],"
                + "\"x-frame-options\":\"SAMEORIGIN\",\"x-policy\":\"rust\",\"set-cookie\":\"theme=dark\","
                + "\"vary\":\"accept-encoding\"}", "<svg/>"),
                request(HttpMethod.GET, "/logo.svg"), DEFAULTS, new VesperaAsyncResponseBodyAdvice());

        assertEquals(List.of("public", "max-age=60"), response.getHeaders("Cache-Control"));
        assertEquals(List.of("SAMEORIGIN"), response.getHeaders("X-Frame-Options"));
        assertEquals(List.of("no-cache"), response.getHeaders("Pragma"), "Rust sent none");
        assertEquals(List.of("filter", "rust"), response.getHeaders("X-Policy"), "set before the proxy ran");
        assertEquals(List.of("SESSION=2", "theme=dark"), response.getHeaders("Set-Cookie"));
        assertEquals(List.of("Cookie", "accept-encoding"), response.getHeaders("Vary"));
    }

    /** Spring answers 406 for these when it has to choose a type itself, after the handler ran. */
    @ParameterizedTest
    @ValueSource(strings = {"json", "text/html; charset", "/"})
    void anUnparsableAcceptHeaderDoesNotCostTheAnswer(String accept) throws Exception {
        for (int status : new int[] {200, 404}) {
            MockHttpServletResponse response = call(wire(status, "{\"x-rust\":\"1\"}", "plain"),
                    request(HttpMethod.GET, "/").header("Accept", accept), NO_FILTER,
                    new VesperaAsyncResponseBodyAdvice());
            assertEquals(status, response.getStatus());
            assertEquals("1", response.getHeader("x-rust"));
            assertNull(response.getContentType(), "Rust sent none");
            assertEquals("plain", response.getContentAsString());
        }
    }

    /** The usual "wrap every body" advice of an application. */
    @ControllerAdvice
    static class WrapEveryBody implements ResponseBodyAdvice<Object> {
        @Override
        public boolean supports(MethodParameter returnType, Class<? extends HttpMessageConverter<?>> converter) {
            return true;
        }

        @Override
        public Object beforeBodyWrite(Object body, MethodParameter returnType, MediaType type,
                Class<? extends HttpMessageConverter<?>> converter, ServerHttpRequest request,
                ServerHttpResponse response) {
            return Map.of("code", 0, "data", body == null ? "" : body);
        }
    }

    @Test
    void anAdviceThatWrapsEveryBodyDoesNotTouchTheRustAnswer() throws Exception {
        MockHttpServletResponse response = call(
                wire(200, "{\"content-type\":\"application/json\"}", "{\"id\":1}"),
                request(HttpMethod.GET, "/users/1"), NO_FILTER,
                new WrapEveryBody(), new VesperaAsyncResponseBodyAdvice());
        assertEquals(200, response.getStatus());
        assertEquals("application/json", response.getContentType());
        assertEquals("{\"id\":1}", response.getContentAsString());

        MockHttpServletResponse failed = call(null, request(HttpMethod.GET, "/users/1"), NO_FILTER,
                new WrapEveryBody(), new VesperaAsyncResponseBodyAdvice());
        assertEquals(500, failed.getStatus());
        assertEquals(ProxyErrors.GENERIC_FAILURE, failed.getContentAsString());
    }

    @Test
    void theProxysOwnErrorDeclaresItsLengthAndKeepsFilterHeaders() throws Exception {
        MockHttpServletResponse response = call(null, request(HttpMethod.GET, "/"), FILTER,
                new VesperaAsyncResponseBodyAdvice());
        assertEquals(500, response.getStatus());
        assertEquals(ProxyErrors.GENERIC_FAILURE, response.getContentAsString());
        assertEquals(Integer.toString(ProxyErrors.GENERIC_FAILURE.length()), response.getHeader("Content-Length"));
        assertEquals(ProxyErrors.CONTENT_TYPE, response.getContentType());
        assertEquals(List.of("id-1"), response.getHeaders("X-Request-Id"));
        assertEquals(List.of("JSESSIONID=1; Path=/; HttpOnly"), response.getHeaders("Set-Cookie"));
    }

    /** Without the advice Spring's converters write a complete entity, as documented. */
    @Test
    void aControllerWiredWithoutTheAdviceStillAnswers() throws Exception {
        MockHttpServletResponse response = call(
                wire(200, "{\"content-type\":\"text/csv\",\"x-rust\":\"1\"}", "a,b"),
                request(HttpMethod.GET, "/file"), NO_FILTER);
        assertEquals(200, response.getStatus());
        assertEquals("text/csv", response.getContentType());
        assertEquals("1", response.getHeader("x-rust"));
        assertEquals("a,b", response.getContentAsString());
    }
}
