package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.lang.reflect.Method;
import org.junit.jupiter.api.Test;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;

/**
 * WebFlux on another server than reactor-netty: the application has neither its classes nor Netty's, and the
 * proxy goes by what Spring shows.
 */
class ReactorNettyAbsentTest {

    private static Object ask(Class<?> type, String method, ServerHttpRequest request) throws Exception {
        Method asked = type.getDeclaredMethod(method, ServerHttpRequest.class);
        asked.setAccessible(true);
        return asked.invoke(null, request);
    }

    @Test
    void aRequestOfAnotherServerShowsNothing() throws Exception {
        Class<?> request = WithoutLibrary.define(ReactorNettyRequest.class, "io.netty.", "reactor.netty.");
        assertNotSame(ReactorNettyRequest.class, request);
        assertThrows(ClassNotFoundException.class,
                () -> request.getClassLoader().loadClass("reactor.netty.http.server.HttpServerRequest"));

        ServerHttpRequest get = MockServerHttpRequest.get("/x").build();
        assertNull(ask(request, "headers", get));
        assertNull(ask(request, "eventLoop", get));
        assertEquals(false, ask(request, "isReceived", get));
        assertEquals(false, ask(request, "isHttp1", get));
        assertEquals(false, ask(request, "connectionClosed", get));
    }
}
