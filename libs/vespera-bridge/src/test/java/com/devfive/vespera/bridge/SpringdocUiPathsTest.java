package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.support.DefaultListableBeanFactory;
import org.springframework.beans.factory.support.RootBeanDefinition;
import org.springframework.core.env.MapPropertySource;
import org.springframework.mock.env.MockEnvironment;

/** {@link SpringdocUiPaths}: which Swagger UI paths are implicitly excluded from the proxy. */
class SpringdocUiPathsTest {

    /** {@code MockEnvironment.withProperty} took a {@code String} before Framework 6.2.8, an {@code Object} since. */
    static MockEnvironment with(Map<String, Object> properties) {
        MockEnvironment env = new MockEnvironment();
        env.getPropertySources().addFirst(new MapPropertySource("test", properties));
        return env;
    }

    @Test
    void defaultPathExcludesTheRedirectAndTheUiResources() {
        assertEquals(List.of("/swagger-ui.html", "/swagger-ui/**"),
                SpringdocUiPaths.excludes(new MockEnvironment(), false));
        assertEquals(List.of("/swagger-ui.html", "/swagger-ui/**", "/webjars/swagger-ui/**"),
                SpringdocUiPaths.excludes(new MockEnvironment(), true));
    }

    @Test
    void customPathKeepsItsParentPrefix() {
        MockEnvironment env = with(Map.of(
                "springdoc.swagger-ui.path", "docs/api/ui.html", "springdoc.webjars.prefix", "/assets/"));
        assertEquals(List.of("/docs/api/ui.html", "/docs/api/swagger-ui/**"),
                SpringdocUiPaths.excludes(env, false));
        assertEquals(List.of("/docs/api/ui.html", "/docs/api/swagger-ui/**", "/assets/swagger-ui/**"),
                SpringdocUiPaths.excludes(env, true));
        assertEquals(List.of("/swagger-ui/**"), SpringdocUiPaths.excludes(
                with(Map.of("springdoc.swagger-ui.path", "/")), false));
    }

    @Test
    void disabledUiExcludesNothing() {
        assertEquals(List.of(), SpringdocUiPaths.excludes(
                with(Map.of("springdoc.swagger-ui.enabled", "false")), false));
    }

    @Test
    void onlyWhenSpringdocsUiConfigurationIsABean() throws Exception {
        DefaultListableBeanFactory beans = new DefaultListableBeanFactory();
        assertTrue(SpringdocUiPaths.excludes(beans, new MockEnvironment(), false).isEmpty(),
                "springdoc-ui on the classpath but not configured");
        beans.registerBeanDefinition(SpringdocUiPaths.SERVLET_UI,
                new RootBeanDefinition(Class.forName(SpringdocUiPaths.SERVLET_UI)));
        assertEquals(List.of("/swagger-ui.html", "/swagger-ui/**"),
                SpringdocUiPaths.excludes(beans, new MockEnvironment(), false));
        assertFalse(SpringdocUiPaths.excludes(beans, new MockEnvironment(), true).iterator().hasNext(),
                "the WebFlux UI is not on this classpath");
    }

    @Test
    void implicitExcludesAddToTheConfiguredOnes() {
        VesperaBridgeProperties props = new VesperaBridgeProperties();
        props.setExcludePatterns(List.of("/internal/**"));
        ProxyPathPatterns patterns = props.proxyPathPatterns(List.of("/swagger-ui/**"));
        assertEquals(List.of("/internal/**", "/swagger-ui/**"), patterns.exclude());
        assertFalse(patterns.matchesPath("/swagger-ui/index.html"));
        assertTrue(patterns.matchesPath("/users"));
        assertTrue(new VesperaBridgeProperties().proxyPathPatterns(List.of()).isDefault());
    }
}
