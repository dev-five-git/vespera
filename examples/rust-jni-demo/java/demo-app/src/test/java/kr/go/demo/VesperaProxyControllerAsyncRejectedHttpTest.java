package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertEquals;

import com.devfive.vespera.bridge.DispatchMode;
import com.devfive.vespera.bridge.DispatchModeResolver;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import org.junit.jupiter.api.Test;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.SpringBootTest.WebEnvironment;
import org.springframework.boot.test.context.TestConfiguration;
import org.springframework.context.annotation.Bean;
import org.springframework.http.HttpMethod;
import org.springframework.http.HttpStatus;
import org.springframework.http.ResponseEntity;

/**
 * An ASYNC request whose response executor refuses the completion. A plain
 * (non-pool) executor has no capacity to reserve, so the request is admitted and
 * the Rust handler runs; the refused completion is then built on the completing
 * thread, and the client gets the executed {@code 200} rather than a
 * {@code 503} that would discard it. The saturated-pool {@code 503} (refused
 * before any dispatch, so the handler never runs) is covered by the unit test
 * {@code AsyncAdmissionTest} in the bridge.
 */
@SpringBootTest(
        classes = {
            VesperaHttpTestApplication.class,
            VesperaProxyControllerAsyncRejectedHttpTest.RejectedAsyncConfiguration.class
        },
        webEnvironment = WebEnvironment.RANDOM_PORT)
class VesperaProxyControllerAsyncRejectedHttpTest extends AbstractVesperaHttpIntegrationTest {

    @TestConfiguration(proxyBeanMethods = false)
    static class RejectedAsyncConfiguration {
        @Bean
        DispatchModeResolver asyncDispatchModeResolver() {
            return request -> DispatchMode.ASYNC;
        }

        @Bean("vesperaBridgeAsyncResponseExecutor")
        Executor rejectingAsyncResponseExecutor() {
            return command -> {
                throw new RejectedExecutionException("test executor saturated");
            };
        }
    }

    @Test
    void refusedAsyncCompletionIsBuiltInlineAndKeepsTheExecutedResponse() {
        ResponseEntity<byte[]> response = exchange(HttpMethod.GET, "/health", null, null);

        assertEquals(HttpStatus.OK, response.getStatusCode());
        assertEquals("ok", new String(response.getBody(), StandardCharsets.UTF_8));
    }
}
