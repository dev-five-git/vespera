package com.devfive.vespera.bridge;

/**
 * Thrown by an {@link AppNameResolver} when a request selects an app that is
 * not exposed through this proxy (see {@code vespera.bridge.exposed-apps}).
 * {@link VesperaProxyController} answers it with {@code 404 Not Found}
 * <em>without</em> dispatching the request to Rust.
 */
public class UnknownAppException extends RuntimeException {

    private static final long serialVersionUID = 1L;

    private final String appName;

    public UnknownAppException(String appName) {
        // The message may reach logs: the raw client value (control characters, a
        // log-forging payload, megabytes) goes through the same loggable form as every
        // other app name in the bridge. appName() keeps the value as selected.
        super(message(appName));
        this.appName = appName;
    }

    /**
     * The built-in resolvers' variant: no stack trace (a client chooses the
     * header value, and the proxy answers {@code 404} without logging the
     * exception) and the message built only if someone asks for it.
     *
     * @param writableStackTrace always {@code false} here; a parameter only to
     *                           tell this constructor from the public one
     */
    UnknownAppException(String appName, boolean writableStackTrace) {
        super(null, null, false, writableStackTrace);
        this.appName = appName;
    }

    private static String message(String appName) {
        return "vespera app '" + AppNames.loggable(String.valueOf(appName)) + "' is not exposed by this proxy";
    }

    @Override
    public String getMessage() {
        String message = super.getMessage();
        return message != null ? message : message(appName);
    }

    /** The rejected app name, as selected by the request. */
    public String appName() {
        return appName;
    }
}
