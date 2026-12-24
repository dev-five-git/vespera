package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;

/**
 * The native calls behind every {@link DispatchMode} the servlet proxy uses
 * except {@code DIRECT} (whose seam is
 * {@link DirectModeDispatcher.PooledDispatch}). An interface only so that a
 * test can run every mode through the real {@link VesperaProxyController}
 * without a cdylib; production always uses {@link #JNI}.
 *
 * <p>The streaming calls declare the {@link IOException} the natives throw
 * without declaring it ({@link VesperaStreamAbortedException}; their public
 * signatures predate it).
 */
interface ProxyNatives {

    /** {@link DispatchMode#SYNC}: parks instead of pinning the carrier on a virtual thread. */
    byte[] sync(byte[] wireRequest, boolean currentThreadIsVirtual);

    /** {@link DispatchMode#ASYNC}. */
    CompletableFuture<byte[]> async(byte[] wireRequest);

    /** {@link DispatchMode#STREAMING}: {@code header} is called once, before the first body byte. */
    void stream(byte[] wireRequest, Consumer<byte[]> header, OutputStream body) throws IOException;

    /** {@link DispatchMode#BIDIRECTIONAL_STREAMING}: {@code wireHeader} is the request without its body. */
    void streamBoth(byte[] wireHeader, Consumer<byte[]> header, InputStream requestBody, OutputStream body)
            throws IOException;

    /** The JNI entry points. */
    ProxyNatives JNI = new ProxyNatives() {
        @Override
        public byte[] sync(byte[] wireRequest, boolean currentThreadIsVirtual) {
            return ParkingDispatch.dispatchBytes(wireRequest, currentThreadIsVirtual);
        }

        @Override
        public CompletableFuture<byte[]> async(byte[] wireRequest) {
            return VesperaBridge.dispatch(wireRequest);
        }

        @Override
        public void stream(byte[] wireRequest, Consumer<byte[]> header, OutputStream body) {
            VesperaBridge.dispatchStreamingWithHeader(wireRequest, header, body);
        }

        @Override
        public void streamBoth(byte[] wireHeader, Consumer<byte[]> header, InputStream requestBody,
                OutputStream body) {
            VesperaBridge.dispatchFullStreamingWithHeader(wireHeader, header, requestBody, body);
        }
    };
}
