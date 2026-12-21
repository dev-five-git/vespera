package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.beans.factory.BeanFactoryUtils;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.SmartInitializingSingleton;
import org.springframework.context.ApplicationContext;
import org.springframework.core.MethodIntrospector;
import org.springframework.core.MethodParameter;
import org.springframework.core.Ordered;
import org.springframework.util.ReflectionUtils;
import org.springframework.web.method.ControllerAdviceBean;
import org.springframework.web.method.HandlerMethod;
import org.springframework.web.method.support.HandlerMethodArgumentResolver;
import org.springframework.web.servlet.HandlerAdapter;
import org.springframework.web.servlet.ModelAndView;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter;
import org.springframework.web.servlet.mvc.method.annotation.ServletRequestMethodArgumentResolver;
import org.springframework.web.servlet.mvc.method.annotation.ServletResponseMethodArgumentResolver;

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
 * The proxy receives the container's response, not Spring's
 * {@code StandardServletAsyncWebRequest} lifecycle wrapper around it: for a
 * request that never starts async processing that wrapper only turns a write
 * failure into {@code AsyncRequestNotUsableException}, which the proxy's own
 * response wrapper does itself ({@link ProxyOutputStream}: same exception,
 * same messages, same refusal after a failure) — without the wrapper's
 * objects, and with a direct-buffer body going straight to a Servlet 6.1
 * container stream.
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
 *   <li>no other {@link HandlerAdapter} bean supports the proxy's handler
 *       method (one that does may be the adapter that serves the proxy
 *       today, and this one would take its place);</li>
 *   <li>every {@link RequestMappingHandlerAdapter} bean is exactly that
 *       class (a subclass may wrap the invocation: tenant context, auditing)
 *       and resolves the proxy's two parameters with Spring's own servlet
 *       request / response argument resolvers (a replaced resolver list could
 *       hand the proxy something else);</li>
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
        // Any other adapter that takes handler methods (an auditing or tenant
        // adapter that delegates to the handler-method one) may be the one
        // DispatcherServlet picks for the proxy today; this adapter (order 0)
        // would silently take its place for proxied requests only.
        HandlerMethod proxyHandler = new HandlerMethod(candidate, proxyMethod);
        for (HandlerAdapter other : BeanFactoryUtils.beansOfTypeIncludingAncestors(
                context, HandlerAdapter.class, true, false).values()) {
            if (other == this || other instanceof RequestMappingHandlerAdapter) {
                continue; // the handler-method adapters are checked one by one below
            }
            boolean takesTheProxy;
            try {
                takesTheProxy = other.supports(proxyHandler);
            } catch (RuntimeException unknown) {
                takesTheProxy = true;
            }
            if (takesTheProxy) {
                return "HandlerAdapter " + other + " (" + other.getClass().getName()
                        + ") also supports the proxy's handler method";
            }
        }
        for (RequestMappingHandlerAdapter adapter : all) {
            if (adapter.getClass() != RequestMappingHandlerAdapter.class) {
                return "RequestMappingHandlerAdapter " + adapter + " is a subclass ("
                        + adapter.getClass().getName() + ")";
            }
            if (!resolvesProxyArgumentsLikeSpring(adapter, candidate)) {
                return "RequestMappingHandlerAdapter " + adapter
                        + " does not resolve the proxy's arguments with Spring's servlet resolvers";
            }
            if (!hasDefaultSettings(adapter)) {
                return "RequestMappingHandlerAdapter " + adapter + " has non-default WebContentGenerator settings";
            }
        }
        return null;
    }

    /**
     * Whether {@code adapter} would pass the proxy the plain request and
     * response: for each of the two parameters, the first argument resolver
     * that supports it is Spring's own
     * ({@code ServletRequestMethodArgumentResolver} /
     * {@code ServletResponseMethodArgumentResolver}, exactly). Custom
     * resolvers a user <em>adds</em> come after those and never see the
     * parameters; a <em>replaced</em> list may put something else first.
     */
    boolean resolvesProxyArgumentsLikeSpring(
            RequestMappingHandlerAdapter adapter, VesperaProxyController candidate) {
        List<HandlerMethodArgumentResolver> resolvers = adapter.getArgumentResolvers();
        if (resolvers == null) {
            return false;
        }
        MethodParameter[] parameters = new HandlerMethod(candidate, proxyMethod).getMethodParameters();
        if (parameters.length != 2) {
            return false;
        }
        return firstResolver(resolvers, parameters[0]) == ServletRequestMethodArgumentResolver.class
                && firstResolver(resolvers, parameters[1]) == ServletResponseMethodArgumentResolver.class;
    }

    private static Class<?> firstResolver(
            List<HandlerMethodArgumentResolver> resolvers, MethodParameter parameter) {
        for (HandlerMethodArgumentResolver resolver : resolvers) {
            if (resolver.supportsParameter(parameter)) {
                return resolver.getClass();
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
        // The container's response: the proxy's wrapper stands in for Spring's
        // lifecycle wrapper (see the class comment).
        Object result = ((VesperaProxyController) ((HandlerMethod) handler).getBean())
                .proxyContainerResponse(request, response);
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
