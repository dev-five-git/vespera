package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.util.List;
import org.springframework.aot.hint.ExecutableMode;
import org.springframework.aot.hint.RuntimeHints;
import org.springframework.aot.hint.RuntimeHintsRegistrar;
import org.springframework.aot.hint.TypeReference;

/**
 * Spring AOT hints of the servlet proxy for a GraalVM native image (Spring
 * Boot {@code nativeCompile}).
 *
 * <p>Everything framework-agnostic (the classes and methods the Rust side
 * looks up through JNI, the bundled {@code native/<platform>/} libraries,
 * {@code Thread.isVirtual}) ships as static reachability metadata under
 * {@code META-INF/native-image/kr.devfive/vespera-bridge/}, so it also applies
 * to plain {@link VesperaClient} apps without Spring. This registrar only adds
 * {@code VesperaProxyController#proxy}, looked up with {@code getMethod} by
 * {@link VesperaPreflightHandlerMapping} (servlet-only). The Spring Security
 * reflection shared with the WebFlux proxy lives in
 * {@link VesperaSecurityRuntimeHints}.
 *
 * <p>Registered through {@code @ImportRuntimeHints} on
 * {@link VesperaBridgeAutoConfiguration}.
 */
public final class VesperaBridgeRuntimeHints implements RuntimeHintsRegistrar {

    @Override
    public void registerHints(RuntimeHints hints, ClassLoader classLoader) {
        hints.reflection().registerMethod(
                VesperaPreflightHandlerMapping.proxyMethod(), ExecutableMode.INVOKE);
        // VesperaProxyHandlerAdapter reads this field (no getter) to check the
        // handler-method adapter's defaults; unreadable, the shortcut stays off.
        hints.reflection().registerType(
                org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter.class,
                builder -> builder.withField("synchronizeOnSession"));
        if (ServletByteBufferWrite.available()) {
            registerByteBufferMethod(hints, classLoader, "org.apache.catalina.connector.CoyoteOutputStream", "write");
            registerByteBufferMethod(hints, classLoader, "org.eclipse.jetty.ee11.servlet.HttpOutput", "write");
        }
        if (ServletByteBufferRead.available()) {
            registerByteBufferMethod(hints, classLoader, "org.apache.catalina.connector.CoyoteInputStream", "read");
            registerByteBufferMethod(hints, classLoader, "org.eclipse.jetty.ee11.servlet.HttpInput", "read");
        }
    }

    /** The stream of a container: whether it overrides {@code method} decides between a direct buffer and a copy. */
    private static void registerByteBufferMethod(
            RuntimeHints hints, ClassLoader classLoader, String type, String method) {
        hints.reflection().registerTypeIfPresent(classLoader, type, builder -> builder.withMethod(
                method, List.of(TypeReference.of(ByteBuffer.class)), ExecutableMode.INVOKE));
    }
}
