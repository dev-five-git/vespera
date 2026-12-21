package com.devfive.vespera.bridge;

/**
 * Optional capabilities of a {@link WireHeaderReader#apply} header sink,
 * split out of {@link WireHeaderReader} (which stays within the 1000-line
 * source cap).
 */
final class WireHeaderSinks {
    private WireHeaderSinks() {}

    /** {@link WireHeaderReader#readMetadataFlags} bit: {@code "panicked":"true"}. */
    static final int FLAG_PANICKED = 1;
    /** {@link WireHeaderReader#readMetadataFlags} bit: {@code "handler_ran":"true"}. */
    static final int FLAG_HANDLER_RAN = 2;

    /**
     * A header sink that also wants to know whether the response metadata
     * carries {@code "panicked":"true"} (a Rust panic caught by the JNI
     * guards) or {@code "handler_ran":"true"} (the handler ran but its
     * response was lost, e.g. a refused DIRECT overflow stash: the request
     * must not be retried blindly).
     */
    interface FlagSink {
        void markPanicked();

        default void markHandlerRan() {}
    }

    /**
     * A header sink that takes {@code content-length} values already parsed
     * ({@link WireHeaderStringSupport#parseContentLength(String)} semantics,
     * {@code -1} when malformed) instead of as a {@code String} it would only
     * parse and drop.
     */
    interface ContentLengthSink {
        void acceptContentLength(long parsed);
    }
}
