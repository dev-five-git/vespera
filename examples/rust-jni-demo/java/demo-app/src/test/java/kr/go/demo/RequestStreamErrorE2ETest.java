package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import com.devfive.vespera.bridge.VesperaBridge;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.Arrays;
import java.util.Map;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/**
 * A request body stream that breaks mid-upload must abort the upload, never end it as a
 * clean EOF. {@code InputStream.read(byte[])} only signals EOF with {@code -1}; any other
 * negative result is a contract violation and the native side answers it as a body error.
 */
class RequestStreamErrorE2ETest {

    private static final Map<String, String> ECHO_HEADERS =
            Map.of("content-type", "application/octet-stream");

    private static final int FIRST_READ = 1024;

    @BeforeAll
    static void loadNative() {
        VesperaBridge.init("rust_jni_demo");
    }

    /** Yields one readable chunk, then reports the given negative value instead of EOF. */
    private static final class BrokenStream extends InputStream {
        private final int badResult;
        private int reads;

        BrokenStream(int badResult) {
            this.badResult = badResult;
        }

        @Override
        public int read() {
            throw new UnsupportedOperationException("the native side uses read(byte[])");
        }

        @Override
        public int read(byte[] b) {
            reads++;
            if (reads == 1) {
                Arrays.fill(b, 0, FIRST_READ, (byte) 'x');
                return FIRST_READ;
            }
            return badResult;
        }

        @Override
        public int read(byte[] b, int off, int len) {
            return read(b);
        }
    }

    private static void uploadThrows(int badResult) throws IOException {
        byte[] header = VesperaBridge.encodeRequestHeader(
                "POST", "/echo/stream", null, ECHO_HEADERS);
        ByteArrayOutputStream sink = new ByteArrayOutputStream();
        assertThrows(IOException.class,
                () -> VesperaBridge.dispatchFullStreaming(header, new BrokenStream(badResult), sink),
                "a read returning " + badResult + " must abort the upload");
    }

    @Test
    void negativeReadOtherThanEofAbortsTheUpload() throws IOException {
        uploadThrows(-2);
    }

    @Test
    void minimumNegativeReadAbortsTheUpload() throws IOException {
        uploadThrows(Integer.MIN_VALUE);
    }

    @Test
    void eofAfterTheSameChunkStillCompletesTheUpload() throws IOException {
        byte[] header = VesperaBridge.encodeRequestHeader(
                "POST", "/echo/stream", null, ECHO_HEADERS);
        ByteArrayOutputStream sink = new ByteArrayOutputStream();
        byte[] response = VesperaBridge.dispatchFullStreaming(header, new BrokenStream(-1), sink);
        assertEquals(200, VesperaBridge.decodeResponse(response).status());
        assertEquals(FIRST_READ, sink.size());
    }
}
