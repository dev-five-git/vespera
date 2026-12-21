package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.DispatchMode;
import jakarta.servlet.Filter;
import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.SpringBootTest.WebEnvironment;
import org.springframework.boot.test.context.TestConfiguration;
import org.springframework.context.annotation.Bean;
import org.springframework.http.HttpMethod;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;

/**
 * Boot 4 / Tomcat 11 (Servlet 6.1): the autoconfigured proxy writes a DIRECT
 * response body with {@code ServletOutputStream.write(ByteBuffer)} — the pooled
 * direct buffer goes to the container without a copy through a heap scratch.
 *
 * <p>The proxy's fast handler adapter hands the proxy the response of the
 * filter chain itself. Before round 4 both handler adapters passed Spring's
 * lifecycle wrapper, whose stream does not override {@code write(ByteBuffer)},
 * so the buffer write never fired in an autoconfigured application: a servlet
 * filter that counts the calls on the stream it hands down saw none.
 */
@SpringBootTest(
        classes = {
            VesperaHttpTestApplication.class,
            DirectByteBufferWriteHttpTest.CountingConfiguration.class,
            DispatchRecorder.Config.class
        },
        webEnvironment = WebEnvironment.RANDOM_PORT)
class DirectByteBufferWriteHttpTest extends AbstractVesperaHttpIntegrationTest {

    static final AtomicInteger BUFFER_WRITES = new AtomicInteger();
    static final AtomicInteger ARRAY_WRITES = new AtomicInteger();

    @Autowired
    private DispatchRecorder recorder;

    /** The container stream, counting how the proxy writes to it. */
    static final class CountingStream extends ServletOutputStream {
        private final ServletOutputStream delegate;

        CountingStream(ServletOutputStream delegate) {
            this.delegate = delegate;
        }

        @Override
        public void write(ByteBuffer buffer) throws IOException {
            BUFFER_WRITES.incrementAndGet();
            delegate.write(buffer);
        }

        @Override
        public void write(int b) throws IOException {
            ARRAY_WRITES.incrementAndGet();
            delegate.write(b);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            ARRAY_WRITES.incrementAndGet();
            delegate.write(b, off, len);
        }

        @Override
        public void flush() throws IOException {
            delegate.flush();
        }

        @Override
        public void close() throws IOException {
            delegate.close();
        }

        @Override
        public boolean isReady() {
            return delegate.isReady();
        }

        @Override
        public void setWriteListener(WriteListener listener) {
            delegate.setWriteListener(listener);
        }
    }

    @TestConfiguration(proxyBeanMethods = false)
    static class CountingConfiguration {
        @Bean
        Filter countingResponseFilter() {
            return (request, response, chain) -> chain.doFilter(request,
                    new HttpServletResponseWrapper((HttpServletResponse) response) {
                        private CountingStream stream;

                        @Override
                        public ServletOutputStream getOutputStream() throws IOException {
                            if (stream == null) {
                                stream = new CountingStream(super.getOutputStream());
                            }
                            return stream;
                        }
                    });
        }
    }

    @Test
    void directBodiesReachTheContainerAsByteBuffers() {
        // Warm up (first-request initialisation writes nothing we count on).
        exchange(HttpMethod.GET, "/health", null, null);

        BUFFER_WRITES.set(0);
        ARRAY_WRITES.set(0);
        ResponseEntity<byte[]> get = exchange(HttpMethod.GET, "/health", null, null);
        assertEquals(200, get.getStatusCode().value());
        assertEquals("ok", new String(get.getBody(), StandardCharsets.UTF_8));
        assertEquals(DispatchMode.DIRECT, recorder.modeOf(get));
        assertEquals(1, BUFFER_WRITES.get(), "the DIRECT body was written as a ByteBuffer");
        assertEquals(0, ARRAY_WRITES.get(), "and not copied through a heap array");

        // A small unsafe request takes DIRECT too; a body larger than Tomcat's
        // 8 KiB response buffer is handed to the socket as a slice of the pooled buffer.
        BUFFER_WRITES.set(0);
        ARRAY_WRITES.set(0);
        byte[] payload = patternedBytes(40 * 1024);
        ResponseEntity<byte[]> post = exchange(
                HttpMethod.POST, "/echo", MediaType.APPLICATION_OCTET_STREAM, payload);
        assertEquals(200, post.getStatusCode().value());
        assertTrue(java.util.Arrays.equals(payload, post.getBody()), "body intact");
        assertEquals(DispatchMode.DIRECT, recorder.modeOf(post));
        assertEquals(1, BUFFER_WRITES.get());
        assertEquals(0, ARRAY_WRITES.get());
    }
}
