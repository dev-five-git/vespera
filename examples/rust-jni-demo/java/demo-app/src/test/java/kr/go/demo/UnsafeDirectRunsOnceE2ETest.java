package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.DispatchMode;
import java.nio.charset.StandardCharsets;
import java.util.UUID;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.SpringBootTest.WebEnvironment;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;

/**
 * Small unsafe requests take DIRECT by default (smart resolver, platform
 * threads): the handler of a non-idempotent request must run exactly once and
 * the response must arrive byte-exact on every DIRECT outcome — the response
 * fits the pooled buffer; it overflows the pooled buffer and is fetched from
 * the native stash into a grown buffer; it is beyond the pool cap and streamed
 * from the stash; it is a {@code text/event-stream} streamed from the stash.
 * Sizes do not assume the pooled buffer's initial capacity: whatever it is,
 * each case asserts one run and the exact bytes.
 */
@SpringBootTest(
        classes = {VesperaHttpTestApplication.class, DispatchRecorder.Config.class},
        webEnvironment = WebEnvironment.RANDOM_PORT)
class UnsafeDirectRunsOnceE2ETest extends AbstractVesperaHttpIntegrationTest {

    /** Beyond the default 4 MiB pool cap (vespera.direct.maxBufferBytes). */
    private static final int BEYOND_POOL_CAP = 5 * 1024 * 1024;

    @Autowired
    private DispatchRecorder recorder;

    private static byte[] pattern(int size) {
        byte[] bytes = new byte[size];
        for (int i = 0; i < size; i++) {
            bytes[i] = (byte) (i % 251);
        }
        return bytes;
    }

    private int runs(String key) {
        ResponseEntity<byte[]> response = exchange(HttpMethod.GET, "/diag/runs/" + key, null, null);
        return Integer.parseInt(new String(response.getBody(), StandardCharsets.UTF_8));
    }

    private ResponseEntity<byte[]> post(String method, String key, String kind, int bytes, byte[] body) {
        HttpHeaders headers = new HttpHeaders();
        headers.setContentType(MediaType.APPLICATION_OCTET_STREAM);
        return exchangeWithHeaders(HttpMethod.valueOf(method),
                "/diag/count/" + key + "/" + kind + "/" + bytes, headers, body);
    }

    private void assertRunsOnce(String method, String kind, int responseBytes, DispatchMode served) {
        String key = UUID.randomUUID().toString();
        byte[] requestBody = patternedBytes(1_000);
        ResponseEntity<byte[]> response = post(method, key, kind, responseBytes, requestBody);

        assertEquals(HttpStatus.OK, response.getStatusCode());
        assertArrayEquals(pattern(responseBytes), response.getBody() == null ? new byte[0] : response.getBody(),
                "byte-exact response");
        assertEquals(Integer.toString(requestBody.length), response.getHeaders().getFirst("x-request-bytes"),
                "the request body reached Rust whole");
        assertEquals(1, runs(key), method + " handler ran exactly once");
        assertEquals(served, recorder.modeOf(response));
    }

    @ParameterizedTest
    @ValueSource(strings = {"POST", "PUT", "PATCH", "DELETE"})
    void smallResponseFitsThePooledBuffer(String method) {
        assertRunsOnce(method, "bin", 100, DispatchMode.DIRECT);
    }

    @ParameterizedTest
    @ValueSource(strings = {"POST", "DELETE"})
    void responseOverflowingThePooledBufferIsFetchedFromTheStash(String method) {
        // Larger than any initial pooled buffer, within the pool cap: an
        // overflow is fetched into a grown buffer (no re-dispatch), and a
        // thread whose buffer already grew serves it directly — one run either way.
        assertRunsOnce(method, "bin", 200 * 1024, DispatchMode.DIRECT);
        assertRunsOnce(method, "bin", 3 * 1024 * 1024, DispatchMode.DIRECT);
    }

    @ParameterizedTest
    @ValueSource(strings = {"POST", "PUT"})
    void responseBeyondThePoolCapIsStreamedFromTheStash(String method) {
        assertRunsOnce(method, "bin", BEYOND_POOL_CAP, DispatchMode.STREAMING);
    }

    @ParameterizedTest
    @ValueSource(strings = {"POST", "PATCH"})
    void eventStreamResponseIsStreamedFromTheStash(String method) {
        assertRunsOnce(method, "sse", 4_000, DispatchMode.STREAMING);
    }

    @ParameterizedTest
    @ValueSource(strings = {"POST"})
    void bodyAboveTheSyncGateStillStreamsBothWays(String method) {
        String key = UUID.randomUUID().toString();
        byte[] requestBody = patternedBytes(300 * 1024);
        ResponseEntity<byte[]> response = post(method, key, "bin", 10, requestBody);
        assertEquals(HttpStatus.OK, response.getStatusCode());
        assertEquals(1, runs(key));
        assertTrue(recorder.modeOf(response) == DispatchMode.BIDIRECTIONAL_STREAMING);
    }
}
