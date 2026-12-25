package com.devfive.vespera.bridge;

/**
 * The {@link VesperaBridge} logger of the classes that run without Spring. A
 * holder of its own, so a program with nothing to report does not initialise
 * the JDK's logging: 60 ms of its first request, unless something else has
 * used it by then (Spring Boot has).
 */
final class BridgeLog {

    static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());

    private BridgeLog() {
    }
}
