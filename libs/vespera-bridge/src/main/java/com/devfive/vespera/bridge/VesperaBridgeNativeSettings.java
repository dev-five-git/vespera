package com.devfive.vespera.bridge;

import java.time.Duration;
import java.util.function.Consumer;

/**
 * Marker bean proving {@code vespera.bridge.native.*} has been forwarded to
 * the native side (and, with {@code vespera.bridge.library-name}, that the
 * library was initialised).  The autoconfigured proxy (servlet controller or
 * reactive handler) depends on it so the settings are applied before the
 * first request.
 *
 * <p>The bean also holds this context's lease on the native runtime: its
 * {@link #close()} (the bean's destroy method) releases the lease and, when
 * this context auto-initialised the library with {@code shutdown-on-close=true},
 * stops the runtime once no other live context still uses it.
 */
public final class VesperaBridgeNativeSettings {
    private final boolean autoInitialized;
    private final VesperaBridgeNativeLifecycle.Lease lease;
    private final boolean stopOnClose;
    private final Duration shutdownTimeout;

    public VesperaBridgeNativeSettings() {
        this(false);
    }

    public VesperaBridgeNativeSettings(boolean autoInitialized) {
        this(autoInitialized, null, false, Duration.ZERO);
    }

    VesperaBridgeNativeSettings(boolean autoInitialized, VesperaBridgeNativeLifecycle.Lease lease,
            boolean stopOnClose, Duration shutdownTimeout) {
        this.autoInitialized = autoInitialized;
        this.lease = lease;
        this.stopOnClose = stopOnClose;
        this.shutdownTimeout = shutdownTimeout;
    }

    /** Whether the autoconfiguration itself called {@link VesperaBridge#init(String)}. */
    public boolean autoInitialized() {
        return autoInitialized;
    }

    /**
     * Releases this context's lease on the native runtime; stops the runtime
     * when this was the last live context and an auto-initialising one asked
     * for {@code shutdown-on-close}. Idempotent.
     */
    public void close() {
        close(timeout -> VesperaBridge.shutdown(timeout));
    }

    /** {@link #close()} with the shutdown action as a test seam. */
    void close(Consumer<Duration> shutdown) {
        VesperaBridgeNativeLifecycle.release(lease, stopOnClose, shutdownTimeout, shutdown);
    }

    /**
     * Forward {@code vespera.bridge.native.*} to the native side and, with
     * {@code vespera.bridge.library-name}, initialise the library — shared by
     * the servlet and reactive autoconfigurations.
     */
    static VesperaBridgeNativeSettings apply(VesperaBridgeProperties props) {
        props.getNative().apply(props.getMaxBufferedResponseBytes());
        boolean owner = autoInit(props.getLibraryName());
        return new VesperaBridgeNativeSettings(owner, VesperaBridgeNativeLifecycle.acquire(),
                stopOnClose(owner, props.isShutdownOnClose()), props.getShutdownTimeout());
    }

    /**
     * Whether closing the context stops the runtime: only a context that
     * auto-initialised the library and asked for {@code shutdown-on-close}.
     */
    static boolean stopOnClose(boolean autoInitialized, boolean shutdownOnClose) {
        return autoInitialized && shutdownOnClose;
    }

    /**
     * {@code vespera.bridge.library-name}: initialise the native library
     * unless the application already did. Returns whether this call loaded it.
     */
    static boolean autoInit(String libraryName) {
        if (libraryName == null || libraryName.isBlank()) {
            return false;
        }
        synchronized (VesperaBridge.class) {
            // Already loaded by the application: init is a no-op for the same
            // library and refuses a different one (IllegalStateException).
            boolean loadedHere = !VesperaBridge.isInitialized();
            VesperaBridge.init(libraryName.trim());
            return loadedHere;
        }
    }
}
