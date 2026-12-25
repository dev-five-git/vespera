package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;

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

    /** The fixture takes a request body of 1 MiB. */
    @Test
    void aMessageCanBeTooLong() throws Exception {
        Client client = connect(start());
        client.socket.sendText("x".repeat((1 << 20) + 1), true);
        assertEquals("close 1009 ", client.hears());
        // What comes after the first word goes nowhere.
        app.hears("gone", "close 1009 ", "gone");
        // One that has much more to send may not get to read that.
        client = connect(server.port());
        client.socket.sendText("x".repeat(20 << 20), true);
        assertNotNull(client.hears());
        app.hears("gone");
    }

    @Test
    void theyCanBeSwitchedOff() {
        assertEquals(ORDINARY, refused(start((ReactiveWebSockets) null)));
        assertEquals(0, app.asked);
    }
}
