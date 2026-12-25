package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Method;
import org.junit.jupiter.api.Test;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;

/**
 * WebFlux on another server than reactor-netty: the application has neither its classes nor Netty's, and the
 * proxy goes by what Spring shows.
 */
class ReactorNettyAbsentTest {

    private static final String REQUEST = ReactorNettyRequest.class.getName();

    /** Defines {@link ReactorNettyRequest} again, in a place that sees no reactor-netty. */
    private static final class OtherServer extends ClassLoader {
        OtherServer() {
            super(ReactorNettyAbsentTest.class.getClassLoader());
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.startsWith("io.netty.") || name.startsWith("reactor.netty.")) {
                throw new ClassNotFoundException(name);
            }
            if (!name.startsWith(REQUEST)) {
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

    private static Object ask(Class<?> type, String method, ServerHttpRequest request) throws Exception {
        Method asked = type.getDeclaredMethod(method, ServerHttpRequest.class);
        asked.setAccessible(true);
        return asked.invoke(null, request);
    }

    @Test
    void aRequestOfAnotherServerShowsNothing() throws Exception {
        OtherServer server = new OtherServer();
        assertThrows(ClassNotFoundException.class,
                () -> server.loadClass("reactor.netty.http.server.HttpServerRequest"));
        Class<?> request = Class.forName(REQUEST, true, server);
        assertNotSame(ReactorNettyRequest.class, request);

        ServerHttpRequest get = MockServerHttpRequest.get("/x").build();
        assertNull(ask(request, "headers", get));
        assertNull(ask(request, "eventLoop", get));
        assertEquals(false, ask(request, "isReceived", get));
        assertEquals(false, ask(request, "isHttp1", get));
        assertEquals(false, ask(request, "connectionClosed", get));
    }
}
