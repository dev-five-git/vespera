package com.devfive.vespera.bridge;

import java.util.function.Supplier;

/**
 * The steps of {@link VesperaBridge#init}, one class for all: for each lambda or method
 * reference the JVM generates and links a class at every start.
 */
enum InitStep implements VesperaNativeLoader.NativeLibraryLoader, Runnable, Supplier<byte[]> {
    LOAD_BUNDLED, LOAD_SYSTEM, VERIFY_VERSION, APPLY_CONFIG;

    @Override
    public void load(String libraryName) {
        if (this == LOAD_BUNDLED) {
            VesperaNativeLoader.loadBundled(libraryName);
        } else {
            System.loadLibrary(libraryName);
        }
    }

    @Override
    public void run() {
        if (this == VERIFY_VERSION) {
            VesperaVersions.verify(this);
        } else {
            VesperaNativeConfig.applyAfterLoad();
        }
    }

    @Override
    public byte[] get() {
        return VesperaBridge.nativeVersion0();
    }
}
