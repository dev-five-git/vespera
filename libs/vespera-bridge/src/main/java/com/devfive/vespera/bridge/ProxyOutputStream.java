package com.devfive.vespera.bridge;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;

import java.io.IOException;
import java.nio.ByteBuffer;

/**
 * The response stream of a proxy request served through
 * {@link VesperaProxyHandlerAdapter}: the container's own stream, with the
 * failure behaviour of the stream Spring's handler-method adapter would have
 * handed to the proxy ({@code StandardServletAsyncWebRequest}'s lifecycle
 * wrapper, for a request that never starts async processing):
 *
 * <ul>
 *   <li>an {@link IOException} of a write / flush / close is rethrown as
 *       {@code AsyncRequestNotUsableException} with Spring's own message
 *       ({@code "ServletOutputStream failed to write: ..."}), the original as
 *       its cause;</li>
 *   <li>after one such failure every later use raises
 *       {@code "Response not usable after response errors."}.</li>
 * </ul>
 *
 * <p>What it does not copy is the wrapper's cost: no async web request with
 * its handler lists and lock, no lifecycle response, and — the reason it
 * exists — it lets a direct {@link ByteBuffer} body reach a container stream
 * that takes one (Servlet 6.1 {@code write(ByteBuffer)}, see
 * {@link ServletByteBufferWrite}), which Spring's wrapper stream does not
 * forward.
 */
final class ProxyOutputStream extends ServletOutputStream {
    private final ServletOutputStream delegate;
    private final ProxyServletResponse response;

    ProxyOutputStream(ServletOutputStream delegate, ProxyServletResponse response) {
        this.delegate = delegate;
        this.response = response;
    }

    @Override
    public boolean isReady() {
        return delegate.isReady();
    }

    @Override
    public void setWriteListener(WriteListener writeListener) {
        delegate.setWriteListener(writeListener);
    }

    @Override
    public void write(int b) throws IOException {
        response.requireUsable();
        try {
            delegate.write(b);
        } catch (IOException failure) {
            throw response.unusable(failure, "ServletOutputStream failed to write");
        }
    }

    @Override
    public void write(byte[] buf, int offset, int len) throws IOException {
        response.requireUsable();
        try {
            delegate.write(buf, offset, len);
        } catch (IOException failure) {
            throw response.unusable(failure, "ServletOutputStream failed to write");
        }
    }

    /**
     * {@link ServletByteBufferWrite#tryWrite} on the container stream:
     * {@code false} (nothing written) when it takes no buffer, so the caller
     * copies through {@link #write(byte[], int, int)} instead.
     *
     * <p>Declined as well for a body larger than the response buffer when the
     * container may compress. Tomcat copies a body that fits its (empty)
     * response buffer into that heap buffer, but passes a larger one to its
     * output filters as direct slices of the caller's buffer, and its
     * {@code GzipOutputFilter} allocates a {@code byte[]} per slice that has no
     * backing array: about the whole body in garbage per response. The
     * scratch copy hands the filters heap arrays and allocates nothing.
     */
    boolean tryWriteBuffer(ByteBuffer body) throws IOException {
        response.requireUsable();
        if (response.containerMayCompress && body.remaining() > response.getBufferSize()) {
            return false;
        }
        try {
            return ServletByteBufferWrite.tryWrite(delegate, body);
        } catch (IOException failure) {
            throw response.unusable(failure, "ServletOutputStream failed to write");
        }
    }

    @Override
    public void flush() throws IOException {
        response.requireUsable();
        try {
            delegate.flush();
        } catch (IOException failure) {
            throw response.unusable(failure, "ServletOutputStream failed to flush");
        }
    }

    @Override
    public void close() throws IOException {
        response.requireUsable();
        try {
            delegate.close();
        } catch (IOException failure) {
            throw response.unusable(failure, "ServletOutputStream failed to close");
        }
    }
}
