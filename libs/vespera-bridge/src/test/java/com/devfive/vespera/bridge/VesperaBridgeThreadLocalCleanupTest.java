package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import static org.junit.jupiter.api.Assertions.assertEquals;

import jakarta.servlet.ServletRequestEvent;
import jakarta.servlet.ServletRequestListener;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.context.annotation.AnnotatedBeanDefinitionReader;
import org.springframework.context.annotation.AnnotationConfigRegistry;
import org.springframework.web.context.support.GenericWebApplicationContext;
import org.junit.jupiter.api.Test;
import org.springframework.context.event.ContextClosedEvent;
import org.springframework.context.support.StaticApplicationContext;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockServletContext;

class VesperaBridgeThreadLocalCleanupTest {

    @Test
    void requestDestructionOnlyClearsBuffersAfterContextStartsClosing() {
        VesperaBridgeThreadLocalCleanup cleanup = new VesperaBridgeThreadLocalCleanup();
        ServletRequestEvent requestEvent = new ServletRequestEvent(
                new MockServletContext(), new MockHttpServletRequest());

        VesperaDirectBufferPool.directPoolForTest();
        cleanup.requestDestroyed(requestEvent);
        assertTrue(VesperaDirectBufferPool.directPoolPresentForTest());

        StaticApplicationContext context = new StaticApplicationContext();
        cleanup.onApplicationEvent(new ContextClosedEvent(context));
        assertFalse(VesperaDirectBufferPool.directPoolPresentForTest());

        VesperaDirectBufferPool.directPoolForTest();
        cleanup.requestDestroyed(requestEvent);
        assertFalse(VesperaDirectBufferPool.directPoolPresentForTest());
        context.close();
    }

    @Test
    void aClosingChildContextDoesNotDisablePooling() {
        StaticApplicationContext parent = new StaticApplicationContext();
        StaticApplicationContext child = new StaticApplicationContext(parent);
        VesperaBridgeThreadLocalCleanup cleanup = new VesperaBridgeThreadLocalCleanup();
        cleanup.setApplicationContext(parent);
        ServletRequestEvent requestEvent = new ServletRequestEvent(
                new MockServletContext(), new MockHttpServletRequest());

        // A child's close event is also delivered to the parent's listeners.
        cleanup.onApplicationEvent(new ContextClosedEvent(child));
        VesperaDirectBufferPool.directPoolForTest();
        cleanup.requestDestroyed(requestEvent);
        assertTrue(VesperaDirectBufferPool.directPoolPresentForTest(), "pooling stays on");

        cleanup.onApplicationEvent(new ContextClosedEvent(parent));
        VesperaDirectBufferPool.directPoolForTest();
        cleanup.requestDestroyed(requestEvent);
        assertFalse(VesperaDirectBufferPool.directPoolPresentForTest());
        child.close();
        parent.close();
    }

    /** WebApplicationContextRunner's mock servlet context makes it a WAR deployment. */
    @Test
    void warDeploymentRegistersTheRequestListener() {
        new WebApplicationContextRunner()
                .withConfiguration(AutoConfigurations.of(
                        VesperaBridgeCoreAutoConfiguration.class, VesperaBridgeAutoConfiguration.class))
                .run(ctx -> {
                    assertEquals(1, ctx.getBeanNamesForType(VesperaBridgeThreadLocalCleanup.class).length);
                    assertEquals(0, ctx.getBeanNamesForType(VesperaBridgeContextCloseCleanup.class).length);
                });
    }

    /**
     * No servlet context while the configuration is processed (the shape of an
     * embedded server): no {@code ServletRequestListener} bean, so Tomcat builds
     * no per-request / per-attribute listener events for the application.
     */
    @Test
    void embeddedServerRegistersNoRequestListener() {
        new WebApplicationContextRunner(NoServletContextWebApplicationContext::new)
                .withConfiguration(AutoConfigurations.of(
                        VesperaBridgeCoreAutoConfiguration.class, VesperaBridgeAutoConfiguration.class))
                .run(ctx -> {
                    assertEquals(0, ctx.getBeanNamesForType(ServletRequestListener.class).length);
                    assertEquals(1, ctx.getBeanNamesForType(VesperaBridgeContextCloseCleanup.class).length);
                });
    }

    @Test
    void embeddedCloseClearsTheClosingThreadAndProxiedRequestsAfterwards() throws Exception {
        StaticApplicationContext parent = new StaticApplicationContext();
        StaticApplicationContext child = new StaticApplicationContext(parent);
        VesperaProxyController controller = new VesperaProxyController(
                request -> null, request -> DispatchMode.SYNC);
        VesperaBridgeContextCloseCleanup cleanup = new VesperaBridgeContextCloseCleanup(
                new org.springframework.beans.factory.support.StaticListableBeanFactory(
                        java.util.Map.of("proxy", controller)).getBeanProvider(VesperaProxyController.class));
        cleanup.setApplicationContext(parent);

        // A child's close is ignored: proxied requests keep their buffers.
        cleanup.onApplicationEvent(new ContextClosedEvent(child));
        VesperaDirectBufferPool.directPoolForTest();
        controller.proxy(new MockHttpServletRequest("GET", "/x"), new MockHttpServletResponse());
        assertTrue(VesperaDirectBufferPool.directPoolPresentForTest(), "pooling stays on");

        cleanup.onApplicationEvent(new ContextClosedEvent(parent));
        assertFalse(VesperaDirectBufferPool.directPoolPresentForTest(), "the closing thread is cleared");
        VesperaDirectBufferPool.directPoolForTest();
        // No native library here: answered 503, and the thread is still cleared.
        controller.proxy(new MockHttpServletRequest("GET", "/x"), new MockHttpServletResponse());
        assertFalse(VesperaDirectBufferPool.directPoolPresentForTest());
        child.close();
        parent.close();
    }

    /**
     * A servlet web application context without a servlet context while its
     * configuration is processed, as an embedded server's context is
     * ({@code @ConditionalOnNotWarDeployment} matches).
     */
    static final class NoServletContextWebApplicationContext extends GenericWebApplicationContext
            implements AnnotationConfigRegistry {
        private final AnnotatedBeanDefinitionReader reader = new AnnotatedBeanDefinitionReader(this);

        @Override
        public void register(Class<?>... componentClasses) {
            reader.register(componentClasses);
        }

        @Override
        public void scan(String... basePackages) {
            throw new UnsupportedOperationException();
        }
    }
}
