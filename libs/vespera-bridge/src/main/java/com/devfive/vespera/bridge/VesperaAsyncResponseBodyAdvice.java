package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.UncheckedIOException;
import java.lang.reflect.Method;
import java.util.Collection;
import org.springframework.beans.BeansException;
import org.springframework.beans.factory.BeanFactoryUtils;
import org.springframework.context.ApplicationContext;
import org.springframework.core.MethodParameter;
import org.springframework.core.io.InputStreamResource;
import org.springframework.http.HttpHeaders;
import org.springframework.http.MediaType;
import org.springframework.http.converter.HttpMessageConverter;
import org.springframework.http.server.ServerHttpRequest;
import org.springframework.http.server.ServerHttpResponse;
import org.springframework.http.server.ServletServerHttpRequest;
import org.springframework.http.server.ServletServerHttpResponse;
import org.springframework.web.bind.annotation.ControllerAdvice;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter;
import org.springframework.web.servlet.mvc.method.annotation.ResponseBodyAdvice;
import org.springframework.web.servlet.support.RequestContextUtils;

/**
 * Writes every {@code ASYNC} proxy response itself, headers and body, like
 * {@code SYNC} / {@code DIRECT} write straight to the servlet response (see
 * {@link AsyncAnswer}):
 *
 * <ul>
 *   <li>headers of filters and of Rust go out side by side — Spring 7.1 would
 *       put an entity's headers over the ones a filter set (a session or CSRF
 *       {@code Set-Cookie}, {@code Vary}). Only a default written while the
 *       request was pending, for want of such a header (Spring Security's
 *       {@code Cache-Control}), gives way to Rust's, which every other mode
 *       has sent by then;</li>
 *   <li>a body without a Rust {@code Content-Type} leaves without one —
 *       Spring's content negotiation would otherwise pick a type from the
 *       request's {@code Accept} header (a browser's {@code text/html}), or
 *       answer {@code 406} when it cannot parse that header;</li>
 *   <li>no message converter runs, so Spring never adds
 *       {@code Content-Disposition: inline;filename=f.txt} (its reflected
 *       file download guard for URLs such as {@code /files/report.pdf});</li>
 *   <li>Spring's conditional-request check never sees Rust's {@code ETag} /
 *       {@code Last-Modified}, so it cannot turn a Rust {@code 200} into a
 *       {@code 304} / {@code 412};</li>
 *   <li>an application's own {@link ResponseBodyAdvice} that wraps every body
 *       does not wrap Rust's.</li>
 * </ul>
 *
 * <p>Only requests the proxy marked ({@link #markProxied}) are touched; every
 * other response body passes through unchanged. Registered by
 * {@link VesperaBridgeAutoConfiguration}; a hand-wired
 * {@link VesperaProxyController} needs this {@code @ControllerAdvice} bean
 * too, otherwise ASYNC responses fall back to Spring's message converters
 * (negotiated type, {@code Content-Disposition}) and lose their validators.
 */
@ControllerAdvice
public final class VesperaAsyncResponseBodyAdvice implements ResponseBodyAdvice<Object> {

    /** Request attribute marking a request the Vespera proxy answers asynchronously. */
    static final String PROXIED_ATTRIBUTE = VesperaAsyncResponseBodyAdvice.class.getName() + ".PROXIED";

    static void markProxied(HttpServletRequest request) {
        request.setAttribute(PROXIED_ATTRIBUTE, Boolean.TRUE);
    }

    /** Marks {@code request}, remembering the proxy's per-request response (what answers it). */
    static void markProxied(HttpServletRequest request, ProxyServletResponse response) {
        request.setAttribute(PROXIED_ATTRIBUTE, response == null ? Boolean.TRUE : response);
    }

    /** Whether the handler adapters of {@code context} all run this advice. */
    record Registration(ApplicationContext context, boolean everywhere) {}

    /**
     * Whether this advice will see the response of {@code request}: decided once
     * per application context ({@code known} is the previous answer, or
     * {@code null}) by what each handler adapter collects its advices from. The
     * proxy leaves the headers to the advice only then.
     */
    static Registration registration(HttpServletRequest request, Registration known) {
        ApplicationContext context = RequestContextUtils.findWebApplicationContext(request);
        if (known != null && known.context() == context) {
            return known;
        }
        if (context == null) {
            return new Registration(null, false);
        }
        boolean everywhere;
        try {
            Collection<RequestMappingHandlerAdapter> adapters = BeanFactoryUtils.beansOfTypeIncludingAncestors(
                    context, RequestMappingHandlerAdapter.class, true, false).values();
            everywhere = !adapters.isEmpty() && adapters.stream().allMatch(adapter -> {
                ApplicationContext own = adapter.getApplicationContext();
                return own != null && BeanFactoryUtils.beanNamesForTypeIncludingAncestors(
                        own, VesperaAsyncResponseBodyAdvice.class, true, false).length != 0;
            });
        } catch (BeansException unavailable) {
            // A context that is closing: the entity Spring writes is complete.
            everywhere = false;
        }
        return new Registration(context, everywhere);
    }

    /** Whether {@code returnType} is that of the proxy's own handler method (not of an exception handler). */
    private static boolean isProxyResult(MethodParameter returnType) {
        if (!VesperaProxyController.class.isAssignableFrom(returnType.getContainingClass())) {
            return false;
        }
        Method method = returnType.getMethod();
        return method != null && method.getName().equals("proxy");
    }

    @Override
    public boolean supports(MethodParameter returnType, Class<? extends HttpMessageConverter<?>> converterType) {
        return true;
    }

    @Override
    public Object beforeBodyWrite(Object body, MethodParameter returnType, MediaType selectedContentType,
            Class<? extends HttpMessageConverter<?>> selectedConverterType, ServerHttpRequest request,
            ServerHttpResponse response) {
        boolean ownBody = body instanceof byte[] || body != null && body.getClass() == InputStreamResource.class;
        boolean proxyResult = isProxyResult(returnType);
        if (!ownBody && !proxyResult || !(request instanceof ServletServerHttpRequest servlet)) {
            return body;
        }
        Object marker = servlet.getServletRequest().getAttribute(PROXIED_ATTRIBUTE);
        if (proxyResult && marker instanceof ProxyServletResponse proxied
                && response instanceof ServletServerHttpResponse out) {
            // Whatever `body` is by now: another advice may have replaced it.
            AsyncAnswer answer = proxied.asyncAnswer();
            if (answer != null) {
                write(answer, proxied, out);
                return null;
            }
        }
        if (!ownBody || marker == null) {
            return body;
        }
        HttpServletResponse servletOut = null;
        String rawContentType = null;
        if (marker instanceof ProxyServletResponse proxied) {
            HttpHeaders validators = proxied.takeDeferredValidators(body);
            if (validators != null) {
                // A Content-Type Spring cannot parse goes on the servlet
                // response itself: ServletServerHttpResponse parses its
                // headers' Content-Type when it writes them.
                rawContentType = validators.getFirst(HttpHeaders.CONTENT_TYPE);
                if (rawContentType != null && response instanceof ServletServerHttpResponse spring) {
                    validators = WireResponseWriter.withoutContentType(validators);
                    servletOut = spring.getServletResponse();
                }
                HttpHeaders out = response.getHeaders();
                validators.forEach(out::addAll);
            }
        }
        try {
            // getBody() commits the entity's status and headers as they are.
            OutputStream out = response.getBody();
            if (servletOut != null) {
                // Not before: the Spring of Boot 3.5.0 parses that one then too.
                servletOut.setHeader(HttpHeaders.CONTENT_TYPE, rawContentType);
            }
            if (body instanceof byte[] bytes) {
                out.write(bytes);
            } else {
                try (InputStream in = ((InputStreamResource) body).getInputStream()) {
                    in.transferTo(out);
                }
            }
        } catch (IOException failure) {
            throw new UncheckedIOException(failure);
        }
        // Nothing left for a message converter to write.
        return null;
    }

    private static void write(AsyncAnswer answer, ProxyServletResponse proxied, ServletServerHttpResponse spring) {
        HttpServletResponse servlet = spring.getServletResponse();
        if (answer.typeStandsIn) {
            // Whichever Spring line: from the headers it holds back, or from the response.
            spring.getHeaders().setContentType(null);
        }
        String filterType = proxied.filterContentType();
        if (filterType != null) {
            // Spring 7.1 has put the entity's type over it.
            servlet.setContentType(filterType);
        }
        try {
            if (answer.typeRefused) {
                // The Spring of Boot 3.5.0 parses the type the response has when it lets
                // its headers go: now, while Rust's, which it refuses, is not there yet.
                spring.flush();
            }
            answer.writeTo(proxied.forDispatch(servlet));
        } catch (IOException failure) {
            throw new UncheckedIOException(failure);
        }
    }
}
