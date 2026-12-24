package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import jakarta.servlet.http.HttpServletResponse;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * The three ways a response header reaches a servlet response (SYNC,
 * streaming, DIRECT) share one pooled accumulator and reader per thread: what
 * one response left in them must never show in another, whether it failed or is
 * not finished yet.
 */
class ResponseHeaderPoolTest {

    @FunctionalInterface
    private interface Writer {
        void write(byte[] wire, HttpServletResponse response) throws Exception;
    }

    private static final List<Writer> WRITERS = List.of(
            (wire, response) -> WireResponseWriter.writeWireResponse(wire, response, "GET"),
            (wire, response) -> WireResponseWriter.applyDecodedHeader(wire, response, "GET"),
            (wire, response) -> WireResponseWriter.applyDirectHeaderAndPositionBody(
                    ByteBuffer.allocateDirect(wire.length).put(0, wire), response, "GET", BridgeThreadState.current()));

    /** With the thread's state in place (else SYNC and streaming do not pool). */
    @BeforeEach
    void pooled() {
        BridgeThreadState.clear();
        BridgeThreadState.current();
    }

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    private static byte[] wire(int status, String members) {
        byte[] header = ("{\"v\":1,\"status\":" + status + ",\"headers\":{" + members + "},\"metadata\":{\"version\":\"1\"}}")
                .getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + header.length + 2).putInt(header.length).put(header).put("ok".getBytes(
                StandardCharsets.UTF_8)).array();
    }

    /** Status and headers, without the {@code Content-Length} only some of the writers set. */
    private static String shown(MockHttpServletResponse response) {
        List<String> out = new ArrayList<>();
        for (String name : response.getHeaderNames()) {
            if (!name.equalsIgnoreCase("content-length")) {
                out.add(name + "=" + response.getHeaders(name));
            }
        }
        return response.getStatus() + " " + out;
    }

    @Test
    void aMalformedHeaderLeavesNothingForTheNextResponse() throws Exception {
        for (String malformed : new String[] {
            "\"x-secret\":\"1\",\"x-note\":\"\\\"2\\\"\",\"x-bad\":5",
            "\"x-secret\":\"1\",\"x-note\":\"\\\"2\\\"\",\"x-bad\":\"\\q\"",
            "\"x-secret\":[\"1\",\"\\\"2\\\"\",\"cut"}) {
            for (Writer failing : WRITERS) {
                for (Writer next : WRITERS) {
                    MockHttpServletResponse refused = new MockHttpServletResponse();
                    assertThrows(IllegalArgumentException.class, () -> failing.write(wire(201, malformed), refused));
                    assertEquals("200 []", shown(refused), "nothing of it was sent");
                    MockHttpServletResponse response = new MockHttpServletResponse();
                    next.write(wire(202, "\"x-a\":\"\\\"a\\\"\",\"x-b\":[\"1\",\"2\"]"), response);
                    assertEquals("202 [x-a=[\"a\"], x-b=[1, 2]]", shown(response));
                }
            }
        }
    }

    /** A response wrapper that answers another request while its own headers are being set. */
    @Test
    void aResponseWrittenWhileAnotherIsBeingWrittenDisturbsNeither() throws Exception {
        byte[] outerWire = wire(207, "\"x-a\":\"\\\"a\\\"\",\"x-b\":[\"1\",\"2\"],\"x-c\":\"\\\"c\\\"\"");
        byte[] innerWire = wire(404, "\"x-b\":\"\\\"inner\\\"\",\"x-z\":[\"8\",\"9\"]");
        for (Writer outer : WRITERS) {
            for (Writer inner : WRITERS) {
                List<String> nested = new ArrayList<>();
                MockHttpServletResponse response = new MockHttpServletResponse() {
                    @Override
                    public void addHeader(String name, String value) {
                        MockHttpServletResponse other = new MockHttpServletResponse();
                        try {
                            inner.write(innerWire, other);
                        } catch (Exception impossible) {
                            throw new AssertionError(impossible);
                        }
                        nested.add(shown(other));
                        super.addHeader(name, value);
                    }
                };
                outer.write(outerWire, response);
                assertEquals("207 [x-a=[\"a\"], x-b=[1, 2], x-c=[\"c\"]]", shown(response));
                assertEquals(java.util.Collections.nCopies(4, "404 [x-b=[\"inner\"], x-z=[8, 9]]"), nested);
            }
        }
    }
}
