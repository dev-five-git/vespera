package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.http.HttpServlet;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Set;
import org.apache.catalina.Context;
import org.apache.catalina.connector.Connector;
import org.apache.catalina.startup.Tomcat;
import org.apache.tomcat.websocket.server.WsSci;
import org.junit.jupiter.api.Test;

/** WebSockets through the servlet proxy on a real Tomcat. */
class ServletWebSocketsTest extends WebSocketProxyContract {

    private Tomcat tomcat;
    private Path baseDir;

    @Override
    int start(String... origins) throws Exception {
        return start(new ServletWebSockets(List.of(origins), 1, app), true);
    }

    private int start(ServletWebSockets webSockets, boolean supported) throws Exception {
        byte[] ordinary = new String(ServletProxyFakes.wire("", new byte[0]), java.nio.charset.StandardCharsets.UTF_8)
                .replace("\"status\":200", "\"status\":" + ORDINARY)
                .getBytes(java.nio.charset.StandardCharsets.UTF_8);
        VesperaProxyController controller = new VesperaProxyController(request -> null,
                new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(events::add), null, null, ServletProxyFakes.cannedDirect(ordinary), true);
        controller.webSockets = webSockets;
        baseDir = Files.createTempDirectory("vespera-tomcat-websocket-");
        tomcat = new Tomcat();
        tomcat.setBaseDir(baseDir.toString());
        Connector connector = new Connector("org.apache.coyote.http11.Http11NioProtocol");
        connector.setPort(0);
        tomcat.getService().addConnector(connector);
        tomcat.setConnector(connector);
        Context context = tomcat.addContext("", baseDir.toString());
        if (supported) {
            // What Spring Boot's TomcatWebSocketServletWebServerCustomizer does.
            context.addServletContainerInitializer(new WsSci(), Set.of());
        }
        Tomcat.addServlet(context, "proxy", new HttpServlet() {
            private static final long serialVersionUID = 1L;

            @Override
            protected void service(HttpServletRequest request, HttpServletResponse response) throws IOException {
                controller.proxyContainerResponse(request, response);
            }
        });
        context.addServletMappingDecoded("/", "proxy");
        tomcat.start();
        return connector.getLocalPort();
    }

    @Override
    void stop() throws Exception {
        if (tomcat != null) {
            tomcat.stop();
            tomcat.destroy();
            LoaderTestSupport.deleteTree(baseDir);
        }
    }

    @Test
    void aServerWithoutWebSocketsPassesTheHandshakeOn() throws Exception {
        int port = start(new ServletWebSockets(List.of(), 1, app), false);
        assertEquals(ORDINARY, refused(port));
        assertEquals(ORDINARY, refused(port));
        assertEquals(0, app.asked);
    }

    @Test
    void theyCanBeSwitchedOff() throws Exception {
        assertEquals(ORDINARY, refused(start(null, true)));
        assertEquals(0, app.asked);
        assertTrue(events.take().status() == ORDINARY);
    }
}
