package com.devfive.vespera.bridge;

/**
 * Whether this is a GraalVM native image. Its code was compiled before it runs, so what a JIT compiler makes
 * free is not: the call of a method handle is interpreted (over 100 ns), and a loop that the JIT finds to have
 * no effect goes over its input.
 */
final class NativeImage {
    private NativeImage() {}

    /** Every image has this property, and nothing else has it. */
    static final boolean RUNNING = System.getProperty("org.graalvm.nativeimage.imagecode") != null;
}
