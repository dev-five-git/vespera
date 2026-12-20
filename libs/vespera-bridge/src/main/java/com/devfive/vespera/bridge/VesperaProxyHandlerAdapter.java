package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.SmartInitializingSingleton;
import org.springframework.context.ApplicationContext;
import org.springframework.core.MethodIntrospector;
import org.springframework.core.Ordered;
import org.springframework.util.ReflectionUtils;
import org.springframework.web.context.request.async.WebAsyncUtils;
import org.springframework.web.method.ControllerAdviceBean;
import org.springframework.web.method.HandlerMethod;
import org.springframework.web.servlet.HandlerAdapter;
import org.springframework.web.servlet.ModelAndView;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter;

import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.List;

/**
 * Calls {@link VesperaProxyController#proxy} directly instead of through
 * {@link RequestMappingHandlerAdapter}, which builds about thirty objects per
 * request (binder factory, model factory, a copy of the invocable handler
 * method, a {@code ModelAndViewContainer} with its model map, argument
 * resolution...) only to pass the request and response to a method that
 * returns {@code null} and never binds, validates or renders anything.
 *
 * <p>Everything around the handler adapter is unchanged: handler mapping
 * (and the best-matching-pattern attribute the {@code http.server.requests}
 * metrics read), interceptors ({@code preHandle} / {@code postHandle} /
 * {@code afterCompletion}), CORS, exception resolvers ({@code @ExceptionHandler}
 * sees the same handler method) and servlet filters such as Spring Security.
 * The proxy receives the response through Spring's own
 * {@code StandardServletAsyncWebRequest} wrapper, exactly as the handler-method
 * adapter passes it, so a failed write still surfaces as
 * {@code AsyncRequestNotUsableException}.
 *
 * <p>Enabled (decided once, after every singleton exists) only when the
 * shortcut is provably equivalent:
 * <ul>
 *   <li>the controller bean is exactly {@link VesperaProxyController} (a
 *       subclass may add handler methods or override {@code proxy});</li>
 *   <li>its {@link DispatchModeResolver} is exactly one of the built-ins,
 *       which never choose {@link DispatchMode#ASYNC} — so {@code proxy()}
 *       always returns {@code null} and there is no async result to handle;</li>
 *   <li>no applicable {@code @ControllerAdvice} declares
 *       {@code @ModelAttribute} methods (the handler-method adapter would run
 *       them before the proxy; {@code @InitBinder} methods only run when an
 *       argument is bound, which never happens for the proxy);</li>
 *   <li>every {@link RequestMappingHandlerAdapter} keeps the default
 *       {@code WebContentGenerator} settings (no supported-methods
 *       restriction, no required session, no cache seconds / cache control /
 *       vary headers, no session synchronization).</li>
 * </ul>
 * Otherwise, or with {@code vespera.bridge.fast-handler-adapter=false}, it
 * supports nothing and the handler-method adapter runs as before.
 */
public final class VesperaProxyHandlerAdapter
        implements HandlerAdapter, Ordered, SmartInitializingSingleton {

    private static final Logger log = LoggerFactory.getLogger(VesperaProxyHandlerAdapter.class);

    private final ApplicationContext context;
    private final ObjectProvider<VesperaProxyController> controllers;
    private final ObjectProvider<RequestMappingHandlerAdapter> adapters;
    private final Method proxyMethod = VesperaPreflightHandlerMapping.proxyMethod();
    /** The controller the shortcut serves; {@code null} while (or when) disabled. */
    private volatile VesperaProxyController controller;

    public VesperaProxyHandlerAdapter(ApplicationContext context,
                                      ObjectProvider<VesperaProxyController> controllers,
                                      ObjectProvider<RequestMappingHandlerAdapter> adapters) {
        this.context = context;
        this.controllers = controllers;
        this.adapters = adapters;
    }

    @Override
    public void afterSingletonsInstantiated() {
        VesperaProxyController candidate = controllers.getIfUnique();
        String refusal = refusal(candidate);
        if (refusal == null) {
            controller = candidate;
        } else if (log.isDebugEnabled()) {
            log.debug("vespera fast handler adapter disabled: {}", refusal);
        }
    }

    /** Why the shortcut cannot be used, or {@code null} when it is equivalent. */
    String refusal(VesperaProxyController candidate) {
        if (candidate == null || candidate.getClass() != VesperaProxyController.class) {
            return "the proxy controller is not exactly VesperaProxyController";
        }
        if (!candidate.neverAsync()) {
            return "a custom DispatchModeResolver may choose ASYNC";
        }
        for (ControllerAdviceBean advice : ControllerAdviceBean.findAnnotatedBeans(context)) {
            Class<?> type = advice.getBeanType();
            if (advice.isApplicableToBeanType(VesperaProxyController.class)
                    && (type == null || !MethodIntrospector.selectMethods(
                            type, RequestMappingHandlerAdapter.MODEL_ATTRIBUTE_METHODS).isEmpty())) {
                return "@ControllerAdvice " + advice + " declares @ModelAttribute methods";
            }
        }
        List<RequestMappingHandlerAdapter> all = adapters.orderedStream().toList();
        if (all.isEmpty()) {
            return "no RequestMappingHandlerAdapter";
        }
        for (RequestMappingHandlerAdapter adapter : all) {
            if (!hasDefaultSettings(adapter)) {
                return "RequestMappingHandlerAdapter " + adapter + " has non-default WebContentGenerator settings";
            }
        }
        return null;
    }

    static boolean hasDefaultSettings(RequestMappingHandlerAdapter adapter) {
        return adapter.getSupportedMethods() == null
                && !adapter.isRequireSession()
                && adapter.getCacheControl() == null
                && adapter.getCacheSeconds() < 0
                && adapter.getVaryByRequestHeaders() == null
                && Boolean.FALSE.equals(synchronizeOnSession(adapter));
    }

    /**
     * {@code synchronizeOnSession} has no getter: read the field, {@code null}
     * when it cannot be read (e.g. a native image without its reflection hint,
     * registered by {@link VesperaBridgeRuntimeHints}) — the shortcut then
     * stays off.
     */
    static Boolean synchronizeOnSession(RequestMappingHandlerAdapter adapter) {
        try {
            Field field = ReflectionUtils.findField(RequestMappingHandlerAdapter.class, "synchronizeOnSession");
            if (field == null || field.getType() != boolean.class) {
                return null;
            }
            ReflectionUtils.makeAccessible(field);
            return field.getBoolean(adapter);
        } catch (ReflectiveOperationException | RuntimeException unreadable) {
            return null;
        }
    }

    /** Whether the shortcut is active (for tests). */
    boolean enabled() {
        return controller != null;
    }

    @Override
    public boolean supports(Object handler) {
        VesperaProxyController target = controller;
        return target != null
                && handler instanceof HandlerMethod method
                && method.getBean() == target
                && method.getMethod().equals(proxyMethod);
    }

    @Override
    public ModelAndView handle(HttpServletRequest request, HttpServletResponse response, Object handler)
            throws Exception {
        // The response as RequestMappingHandlerAdapter hands it to a handler
        // method (Servlet spec 2.3.3.4 lifecycle wrapper).
        HttpServletResponse lifecycleResponse = WebAsyncUtils.createAsyncWebRequest(request, response)
                .getNativeResponse(HttpServletResponse.class);
        Object result = ((VesperaProxyController) ((HandlerMethod) handler).getBean())
                .proxy(request, lifecycleResponse);
        if (result != null) {
            // Unreachable: enabled only with resolvers that never choose ASYNC.
            throw new IllegalStateException("vespera fast handler adapter got an async proxy result");
        }
        return null;
    }

    /**
     * Spring Framework 6.x {@code HandlerAdapter#getLastModified} (removed in
     * 7): no last-modified support, as {@link RequestMappingHandlerAdapter}.
     */
    public long getLastModified(HttpServletRequest request, Object handler) {
        return -1;
    }

    /** Before {@link RequestMappingHandlerAdapter} (lowest precedence). */
    @Override
    public int getOrder() {
        return 0;
    }
}
