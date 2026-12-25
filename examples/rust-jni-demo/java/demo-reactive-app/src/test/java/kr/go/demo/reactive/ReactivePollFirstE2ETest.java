package kr.go.demo.reactive;

import org.springframework.test.context.TestPropertySource;

/**
 * All of {@link ReactiveProxyE2ETest} with {@code vespera.bridge.reactive-poll-first}: the event loop runs the
 * Rust handlers itself up to their first wait, and no client notices.
 */
@TestPropertySource(properties = "vespera.bridge.reactive-poll-first=true")
class ReactivePollFirstE2ETest extends ReactiveProxyE2ETest {

    @Override
    boolean pollsFirst() {
        return true;
    }
}
