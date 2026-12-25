package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.util.List;

/**
 * An application without an optional library: defines a class of the bridge, and what is nested in it, once
 * more, in a place that sees no class of that library.
 */
final class WithoutLibrary extends ClassLoader {
    private final String redefined;
    private final List<String> missing;

    private WithoutLibrary(Class<?> redefined, String... missing) {
        super(redefined.getClassLoader());
        this.redefined = redefined.getName();
        this.missing = List.of(missing);
    }

    /** {@code type} as it is where no class whose name starts with one of {@code missing} can be found. */
    static Class<?> define(Class<?> type, String... missing) throws ClassNotFoundException {
        return Class.forName(type.getName(), true, new WithoutLibrary(type, missing));
    }

    @Override
    protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
        if (missing.stream().anyMatch(name::startsWith)) {
            throw new ClassNotFoundException(name);
        }
        if (!name.startsWith(redefined)) {
            return super.loadClass(name, resolve);
        }
        synchronized (getClassLoadingLock(name)) {
            Class<?> loaded = findLoadedClass(name);
            return loaded != null ? loaded : define(name);
        }
    }

    private Class<?> define(String name) throws ClassNotFoundException {
        try (InputStream in = getResourceAsStream(name.replace('.', '/') + ".class")) {
            byte[] file = in.readAllBytes();
            return defineClass(name, file, 0, file.length);
        } catch (IOException unreadable) {
            throw new ClassNotFoundException(name, unreadable);
        }
    }
}
