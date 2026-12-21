package com.devfive.vespera.bridge;

import jakarta.servlet.ServletRequestEvent;
import jakarta.servlet.ServletRequestListener;
import org.springframework.context.ApplicationContext;
import org.springframework.context.ApplicationContextAware;
import org.springframework.context.ApplicationListener;
import org.springframework.context.event.ContextClosedEvent;

/**
 * Spring lifecycle hook for vespera-bridge ThreadLocal buffers.
 *
 * <p>The DIRECT fast path intentionally keeps per-thread direct buffers hot in
 * {@link VesperaDirectBufferPool}.  A static {@code ThreadLocal} can otherwise
 * retain buffers on servlet worker threads across webapp redeploys when the
 * worker pool outlives the Spring context.  This listener marks the context as
 * closing and clears vespera buffers from any worker thread as its in-flight
 * request is destroyed; it also clears the thread that receives the close event.
 *
 * <p>Only the close of the context this bean belongs to counts: Spring also
 * publishes a child context's {@link ContextClosedEvent} to its parent, and a
 * closed child (per-job contexts, {@code SpringApplicationBuilder.child})
 * must not disable buffer pooling for the still-running web context.  An
 * instance created outside a context (no {@link #setApplicationContext}) reacts
 * to any close event.
 *
 * <p>Normal request handling is unchanged: before shutdown, request destruction
 * only reads one volatile boolean and leaves pooling intact.
 *
 * <p>Autoconfigured for WAR deployments only: a registered request listener
 * makes Tomcat build a listener event for every request and every request
 * attribute change of the application, and an embedded server's worker
 * threads stop with the context anyway, so an embedded application gets the
 * listener-free {@link VesperaBridgeContextCloseCleanup} instead (the close
 * then clears the closing thread and the threads that finish a proxied
 * request). Declaring this bean yourself restores the listener everywhere.
 * {@code vespera.bridge.clear-threadlocals-after-request} is unaffected: its
 * filter clears after every request in either deployment.
 *
 * <p><strong>Embedded server whose worker threads outlive the context.</strong>
 * The embedded default assumes the worker pool stops with the context. It
 * does not when the application hands the connector a shared, long-lived
 * {@code Executor} (a {@code TomcatConnectorCustomizer} /
 * {@code JettyServerCustomizer} / Undertow worker shared between servers),
 * when several contexts are served by one server, or when the context is
 * restarted in place (Spring Cloud {@code /actuator/restart}, devtools): a
 * worker that serves no proxied request after the close then keeps its
 * buffers (two direct buffers of 8-16 KiB up to
 * {@code vespera.direct.maxRetainedBytes}, plus small heap scratches) for as
 * long as the thread lives. Restore the per-request cleanup in one of two ways:
 * <pre>{@code
 * @Bean
 * VesperaBridgeThreadLocalCleanup vesperaBridgeThreadLocalCleanup() {
 *     return new VesperaBridgeThreadLocalCleanup();   // clears each worker once the context closes
 * }
 * }</pre>
 * or {@code vespera.bridge.clear-threadlocals-after-request=true} (clears
 * after <em>every</em> request, so the DIRECT path reallocates its buffers
 * per request: only for redeploy-heavy setups).
 */
public final class VesperaBridgeThreadLocalCleanup
        implements ServletRequestListener, ApplicationListener<ContextClosedEvent>,
                ApplicationContextAware {

    private volatile boolean closing;
    private volatile ApplicationContext context;

    @Override
    public void setApplicationContext(ApplicationContext applicationContext) {
        this.context = applicationContext;
    }

    @Override
    public void onApplicationEvent(ContextClosedEvent event) {
        ApplicationContext own = context;
        if (own != null && event.getApplicationContext() != own) {
            return;
        }
        closing = true;
        VesperaBridge.clearCurrentThreadBuffers();
    }

    @Override
    public void requestDestroyed(ServletRequestEvent sre) {
        if (closing) {
            VesperaBridge.clearCurrentThreadBuffers();
        }
    }
}
