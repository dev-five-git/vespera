package com.devfive.vespera.bridge;

import java.nio.file.Path;

/**
 * Child JVM of {@link NativeCacheSweepTest}: claims a cache directory like a JVM that loaded
 * the library from it, says so on stdout, and keeps it until stdin closes.
 */
public final class NativeCacheHolderMain {

    private NativeCacheHolderMain() {
    }

    public static void main(String[] args) throws Exception {
        boolean held = NativeCacheSweep.hold(Path.of(args[0]), Long.parseLong(args[1]));
        System.out.println(held ? "held" : "not-held");
        System.out.flush();
        while (System.in.read() != -1) {
            // wait for the parent to close stdin
        }
    }
}
