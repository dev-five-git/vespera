package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.util.List;
import org.junit.jupiter.api.Test;

/** WebSockets through the WebFlux proxy on a real reactor-netty server. */
class ReactiveWebSocketsTest extends WebSocketProxyContract {

    private ReactiveNettyFixture server;

    @Override
    int start(String... origins) {
        return start(new ReactiveWebSockets(List.of(origins), app));
    }

    private int start(ReactiveWebSockets webSockets) {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        transport.response = ReactiveTestSupport.responseWire(ORDINARY, "{}", "");
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(events::add), CorsHandling.RUST);
        handler.webSockets = webSockets;
        server = new ReactiveNettyFixture(handler, beans -> { });
        return server.port();
    }

    @Override
    void stop() {
        if (server != null) {
            server.close();
        }
    }

    @Test
    void theyCanBeSwitchedOff() {
        assertEquals(ORDINARY, refused(start((ReactiveWebSockets) null)));
        assertEquals(0, app.asked);
    }
}
