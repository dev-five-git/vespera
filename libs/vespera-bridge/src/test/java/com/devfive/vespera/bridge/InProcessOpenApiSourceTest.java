package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import org.junit.jupiter.api.Test;

/** The error-body preview of {@link InProcessOpenApiSource} cuts on a code-point boundary. */
class InProcessOpenApiSourceTest {

    private static final String PAIR = "😀"; // U+1F600: two UTF-16 units

    private static byte[] responseWire(int status, String body) {
        byte[] header = ("{\"v\":1,\"status\":" + status + ",\"headers\":{},\"metadata\":{}}")
                .getBytes(StandardCharsets.UTF_8);
        byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + header.length + bytes.length)
                .putInt(header.length).put(header).put(bytes).array();
    }

    private static String failureMessage(String body) {
        InProcessOpenApiSource source = new InProcessOpenApiSource(app -> "/openapi.json",
                () -> true, wire -> responseWire(500, body));
        return assertThrows(IllegalStateException.class,
                () -> source.openApiJson("_default")).getMessage();
    }

    @Test
    void cutBacksOffWhenAPairStraddlesTheLimit() {
        // The pair occupies chars 199 and 200: a plain cut at 200 would keep only its high
        // surrogate, so the preview stops before the pair.
        String body = "a".repeat(199) + PAIR + "tail";

        assertEquals("GET /openapi.json on vespera app '_default' answered 500: "
                + "a".repeat(199) + "...", failureMessage(body));
    }

    @Test
    void aPairThatFitsTheLimitIsKeptWhole() {
        // The pair occupies chars 198 and 199, so the cut at 200 keeps it intact.
        String body = "a".repeat(198) + PAIR + "tail";

        assertEquals("GET /openapi.json on vespera app '_default' answered 500: "
                + "a".repeat(198) + PAIR + "...", failureMessage(body));
    }
}
