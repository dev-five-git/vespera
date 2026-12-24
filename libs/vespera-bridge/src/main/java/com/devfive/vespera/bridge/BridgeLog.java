package com.devfive.vespera.bridge;

/**
 * The {@link VesperaBridge} logger for the classes that run while the native
 * library is loaded and configured. A holder of its own, so a start with
 * nothing to report does not initialise the JDK's logging (some 40 classes in
 * a JVM that has not used it yet).
 */
final class BridgeLog {

    static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());

    private BridgeLog() {
    }
}
