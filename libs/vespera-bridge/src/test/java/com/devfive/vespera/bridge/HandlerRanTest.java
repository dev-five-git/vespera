package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.slf4j.LoggerFactory;

/**
 * {@code "handler_ran":"true"} (a refused DIRECT overflow stash), the DIRECT
 * stash ceiling knobs and the Servlet 6.1 zero-copy body write.
 */
@ExtendWith(NativeConfigReset.class)
class HandlerRanTest {

    private static final String HANDLER_RAN_HEADER =
            "{\"v\":1,\"status\":500,\"headers\":{\"content-type\":\"text/plain; charset=utf-8\"},"
                    + "\"metadata\":{\"version\":\"0.9.1\",\"handler_ran\":\"true\"}}";

    private static HeaderPolicy.ResponseHeaderAccumulator apply(String header) {
        HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
        byte[] json = header.getBytes(StandardCharsets.UTF_8);
        acc.status = WireHeaderReader.apply(json, 0, json.length, acc);
        return acc;
    }

    private static byte[] wire(String header, String body) {
        byte[] json = header.getBytes(StandardCharsets.UTF_8);
        byte[] text = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + json.length + text.length)
                .putInt(json.length).put(json).put(text).array();
    }

    @Test
    void headerReaderFlagsHandlerRanAndPanicked() {
        HeaderPolicy.ResponseHeaderAccumulator acc = apply(HANDLER_RAN_HEADER);
        assertEquals(500, acc.status);
        assertTrue(acc.handlerRan);
        assertFalse(acc.panicked);

        acc = apply("{\"v\":1,\"status\":500,\"headers\":{},"
                + "\"metadata\":{\"panicked\":\"true\",\"handler_ran\":\"false\"}}");
        assertTrue(acc.panicked);
        assertFalse(acc.handlerRan, "only the string \"true\" flags it");

        // An escaped key is decoded, not mistaken for another member; the last value wins.
        acc = apply("{\"v\":1,\"status\":500,\"headers\":{},"
                + "\"metadata\":{\"handler\\u005fran\":\"true\",\"panicked\":\"true\",\"panicked\":\"no\"}}");
        assertTrue(acc.handlerRan);
        assertFalse(acc.panicked);

        acc = apply("{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{\"version\":\"x\"}}");
        assertFalse(acc.handlerRan);
        assertFalse(acc.panicked);
    }

    @Test
    void clientResponseExposesHandlerRan() {
        VesperaResponse response = new VesperaResponse(
                VesperaBridge.decodeResponse(wire(HANDLER_RAN_HEADER, "lost")));
        assertTrue(response.handlerRan());
        assertFalse(response.panicked());
        VesperaResponse plain = new VesperaResponse(VesperaBridge.decodeResponse(
                wire("{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}", "ok")));
        assertFalse(plain.handlerRan());
    }

    @Test
    void proxyWarnsOnceThatAnUnsafeHandlerAlreadyRan() {
        ch.qos.logback.classic.Logger logger = (ch.qos.logback.classic.Logger)
                LoggerFactory.getLogger(HandlerRanTest.class);
        ch.qos.logback.core.read.ListAppender<ch.qos.logback.classic.spi.ILoggingEvent> logged =
                new ch.qos.logback.core.read.ListAppender<>();
        logged.start();
        logger.addAppender(logged);
        try {
            for (String method : List.of("POST", "GET")) {
                ProxyExchange exchange = new ProxyExchange(logger, List.of(), method, null);
                exchange.path = "/p";
                ProxyServletResponse response = new ProxyServletResponse(
                        new org.springframework.mock.web.MockHttpServletResponse(), null, null);
                response.exchange = exchange;
                ProxyServletResponse.markHandlerRan(response);
                assertTrue(exchange.handlerRan);
                exchange.complete(500, false);
            }
            List<String> warnings = logged.list.stream()
                    .filter(e -> e.getLevel() == ch.qos.logback.classic.Level.WARN)
                    .map(ch.qos.logback.classic.spi.ILoggingEvent::getFormattedMessage)
                    .toList();
            assertEquals(2, warnings.size(), warnings.toString());
            assertTrue(warnings.get(0).startsWith(
                    "vespera handler already ran (response lost; do not retry blindly) on POST /p "),
                    warnings.get(0));
            assertTrue(warnings.get(1).startsWith("vespera server error on GET /p "), warnings.get(1));
        } finally {
            logger.detachAppender(logged);
        }
        // Not a proxy wrapper: ignored.
        ProxyServletResponse.markHandlerRan(new org.springframework.mock.web.MockHttpServletResponse());
    }

    @Test
    void stashCeilingsArePendingBeforeInit() {
        Assumptions.assumeFalse(NativeConfigReset.nativeLoaded(),
                "pending values exist only before the library loads");
        assertEquals("vespera.direct.stash.maxEntries", VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.property);
        assertEquals("vespera.direct.stash.maxBytes", VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.property);
        assertEquals("vespera.direct.stash.ttlMillis", VesperaNativeConfig.DIRECT_STASH_TTL_MILLIS.property);
        assertTrue(VesperaNativeConfig.configureDirectStash(16, -1, 5000));
        assertEquals(16, VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.resolve());
        assertEquals(-1, VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.resolve(), "negative: untouched");
        assertEquals(5000, VesperaNativeConfig.DIRECT_STASH_TTL_MILLIS.resolve());
        // Missing native hooks: reported as not applied, never thrown.
        assertFalse(VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.apply(
                1, VesperaNativeConfig::configureDirectStashMaxBytes0));

        VesperaBridgeProperties.Native props = new VesperaBridgeProperties.Native();
        props.setDirectStashMaxEntries(8);
        props.setDirectStashMaxBytes(1L << 20);
        props.setDirectStashTtl(Duration.ofSeconds(2));
        props.apply();
        assertEquals(8, VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.resolve());
        assertEquals(1L << 20, VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.resolve());
        assertEquals(2000, VesperaNativeConfig.DIRECT_STASH_TTL_MILLIS.resolve());
    }

    @Test
    void stashPropertiesRejectNonPositiveValues() {
        VesperaBridgeProperties.Native props = new VesperaBridgeProperties.Native();
        assertThrows(IllegalArgumentException.class, () -> props.setDirectStashMaxEntries(0));
        assertThrows(IllegalArgumentException.class, () -> props.setDirectStashMaxBytes(0L));
        assertThrows(IllegalArgumentException.class, () -> props.setDirectStashTtl(Duration.ZERO));
        assertThrows(IllegalArgumentException.class, () -> props.setDirectStashTtl(Duration.ofSeconds(-1)));
        props.setDirectStashTtl(null);
        props.setDirectStashMaxEntries(null);
        props.setDirectStashMaxBytes(null);
    }

    /** A servlet stream that overrides {@code write(ByteBuffer)} (an override on Servlet 6.1 only). */
    static final class ByteBufferStream extends ServletOutputStream {
        final ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        int byteBufferWrites;

        @Override
        public void write(int b) {
            bytes.write(b);
        }

        public void write(ByteBuffer buffer) {
            byteBufferWrites++;
            while (buffer.hasRemaining()) {
                bytes.write(buffer.get());
            }
        }

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setWriteListener(WriteListener listener) {}
    }

    /** A servlet stream that does not override {@code write(ByteBuffer)}. */
    static final class PlainStream extends ServletOutputStream {
        final ByteArrayOutputStream bytes = new ByteArrayOutputStream();

        @Override
        public void write(int b) {
            bytes.write(b);
        }

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setWriteListener(WriteListener listener) {}
    }

    @Test
    void directBodyGoesStraightToAServlet61StreamThatOverridesByteBufferWrites() throws IOException {
        ByteBuffer body = ByteBuffer.allocateDirect(5).put("hello".getBytes(StandardCharsets.UTF_8)).flip();
        ByteBufferStream stream = new ByteBufferStream();
        boolean servlet61 = ServletByteBufferWrite.available();
        VesperaDirectBufferPool.writeDirectBody(body, stream);
        assertEquals("hello", stream.bytes.toString(StandardCharsets.UTF_8));
        assertEquals(servlet61 ? 1 : 0, stream.byteBufferWrites);

        // The API default would copy into a fresh heap array: never used.
        assertFalse(ServletByteBufferWrite.overridesWrite(PlainStream.class));
        assertTrue(ServletByteBufferWrite.overridesWrite(ByteBufferStream.class));
        PlainStream plain = new PlainStream();
        ByteBuffer again = ByteBuffer.allocateDirect(2).put((byte) 'o').put((byte) 'k').flip();
        assertFalse(ServletByteBufferWrite.tryWrite(plain, again));
        VesperaDirectBufferPool.writeDirectBody(again, plain);
        assertEquals("ok", plain.bytes.toString(StandardCharsets.UTF_8));
        assertFalse(ServletByteBufferWrite.tryWrite(new ByteArrayOutputStream(), again));
    }
}
