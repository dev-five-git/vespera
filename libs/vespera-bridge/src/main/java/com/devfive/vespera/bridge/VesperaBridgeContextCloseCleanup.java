package com.devfive.vespera.bridge;

import org.springframework.beans.factory.ObjectProvider;
import org.springframework.context.ApplicationContext;
import org.springframework.context.ApplicationContextAware;
import org.springframework.context.ApplicationListener;
import org.springframework.context.event.ContextClosedEvent;

/**
 * Context-close half of {@link VesperaBridgeThreadLocalCleanup} for an
 * application on an <em>embedded</em> server, registered instead of it.
 *
 * <p>It is deliberately not a {@code ServletRequestListener}: once any
 * application event listener is registered, Tomcat builds a
 * {@code ServletRequestEvent} for every request's init and destroy and a
 * {@code ServletRequestAttributeEvent} for every {@code setAttribute} /
 * {@code removeAttribute} (Spring MVC and Security make 10-20 per request),
 * for every request of the application, proxied or not
 * ({@code StandardContext.fireRequestInitEvent} /
 * {@code Request.notifyAttributeAssigned}). An embedded server stops its
 * worker threads together with the context, so their per-thread buffers go
 * with them; this bean only clears the thread that receives the close event
 * and tells the proxy controllers to clear the threads that finish a proxied
 * request while the server drains (one volatile read per request before
 * that).
 *
 * <p>Only the close of the context this bean belongs to counts (see
 * {@link VesperaBridgeThreadLocalCleanup}).
 */
final class VesperaBridgeContextCloseCleanup
        implements ApplicationListener<ContextClosedEvent>, ApplicationContextAware {

    private final ObjectProvider<VesperaProxyController> proxies;
    private volatile ApplicationContext context;

    VesperaBridgeContextCloseCleanup(ObjectProvider<VesperaProxyController> proxies) {
        this.proxies = proxies;
    }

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
        proxies.orderedStream().forEach(VesperaProxyController::markContextClosing);
        VesperaBridge.clearCurrentThreadBuffers();
    }
}
