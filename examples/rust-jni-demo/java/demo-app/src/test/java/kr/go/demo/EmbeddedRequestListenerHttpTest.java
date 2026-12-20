package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertEquals;

import jakarta.servlet.ServletRequestAttributeListener;
import jakarta.servlet.ServletRequestListener;
import java.util.Arrays;
import org.apache.catalina.Container;
import org.apache.catalina.Context;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.SpringBootTest.WebEnvironment;
import org.springframework.boot.tomcat.TomcatWebServer;
import org.springframework.boot.web.server.context.WebServerApplicationContext;

/**
 * The real embedded Tomcat of the demo registers no request / request-attribute
 * listener: Tomcat then builds no {@code ServletRequestEvent} per request and no
 * {@code ServletRequestAttributeEvent} per {@code setAttribute} /
 * {@code removeAttribute} ({@code StandardContext.fireRequestInitEvent} and
 * {@code Request.notifyAttributeAssigned} return early on an empty listener
 * array). Before 0.9.2 the bridge's {@code VesperaBridgeThreadLocalCleanup}
 * was such a listener in every servlet application.
 */
@SpringBootTest(classes = VesperaHttpTestApplication.class, webEnvironment = WebEnvironment.RANDOM_PORT)
class EmbeddedRequestListenerHttpTest extends AbstractVesperaHttpIntegrationTest {

    @Autowired
    private WebServerApplicationContext context;

    @Test
    void embeddedTomcatHasNoRequestListeners() {
        TomcatWebServer server = (TomcatWebServer) context.getWebServer();
        long requestListeners = 0;
        for (Container host : server.getTomcat().getEngine().findChildren()) {
            for (Container child : host.findChildren()) {
                Object[] listeners = ((Context) child).getApplicationEventListeners();
                requestListeners += Arrays.stream(listeners)
                        .filter(listener -> listener instanceof ServletRequestListener
                                || listener instanceof ServletRequestAttributeListener)
                        .count();
            }
        }
        assertEquals(0, requestListeners);
        // and the proxy still serves requests
        assertEquals(200, exchange(org.springframework.http.HttpMethod.GET, "/health", null, null)
                .getStatusCode().value());
    }
}
