package com.devfive.vespera.bridge;

import java.lang.reflect.Method;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.Arrays;
import java.util.Collection;
import java.util.List;

/**
 * Reads Spring Security authorities from an authenticated principal
 * reflectively ({@code Authentication#getAuthorities()} then
 * {@code GrantedAuthority#getAuthority()}), so the bridge keeps no
 * dependency on Spring Security. Shared by {@link ServletPrincipalResolver}
 * and {@link ExchangePrincipalResolver}; servlet- and WebFlux-free.
 *
 * <p>Package-private: an internal collaborator of the principal resolvers.
 */
final class SecurityAuthorities {

    static final String AUTHENTICATION = "org.springframework.security.core.Authentication";
    static final String GRANTED_AUTHORITY = "org.springframework.security.core.GrantedAuthority";
    static final String ANONYMOUS_TOKEN =
            "org.springframework.security.authentication.AnonymousAuthenticationToken";

    /** {@code Authentication}, or {@code null} without Spring Security. */
    private final Class<?> authenticationType;
    /** {@code GrantedAuthority}, or {@code null} without Spring Security. */
    private final Class<?> grantedAuthorityType;
    /**
     * {@code Authentication#getAuthorities()} as {@code (Object)Object}, or
     * {@code null}: built once, so a call is an {@code invokeExact} (no
     * per-call {@code Object[]} argument array as with {@code Method.invoke}).
     * Unreflected from the {@link Method}, which
     * {@link VesperaSecurityRuntimeHints} registers for invocation, so it
     * also resolves in a GraalVM native image.
     */
    private final MethodHandle getAuthorities;
    /** {@code GrantedAuthority#getAuthority()} as {@code (Object)Object}, or {@code null}. */
    private final MethodHandle getAuthority;

    /** Detects Spring Security on the bridge's own class loader. */
    SecurityAuthorities() {
        this(load(AUTHENTICATION), load(GRANTED_AUTHORITY));
    }

    /**
     * Reads authorities through {@code authenticationType#getAuthorities()}
     * and {@code grantedAuthorityType#getAuthority()}; a {@code null} type (or
     * a missing method) disables authorities.
     */
    SecurityAuthorities(Class<?> authenticationType, Class<?> grantedAuthorityType) {
        MethodHandle authorities = handle(method(authenticationType, "getAuthorities"));
        MethodHandle authority = handle(method(grantedAuthorityType, "getAuthority"));
        boolean enabled = authorities != null && authority != null;
        this.authenticationType = enabled ? authenticationType : null;
        this.grantedAuthorityType = enabled ? grantedAuthorityType : null;
        this.getAuthorities = enabled ? authorities : null;
        this.getAuthority = enabled ? authority : null;
    }

    private static MethodHandle handle(Method method) {
        if (method == null) {
            return null;
        }
        try {
            return MethodHandles.publicLookup().unreflect(method)
                    .asType(MethodType.methodType(Object.class, Object.class));
        } catch (IllegalAccessException inaccessible) {
            return null;
        }
    }

    /** Spring Security authorities of {@code principal} ({@code null}s skipped), or none. */
    List<String> of(Object principal) {
        if (getAuthorities == null || !authenticationType.isInstance(principal)) {
            return List.of();
        }
        if (!(invoke(getAuthorities, principal) instanceof Iterable<?> items)) {
            return List.of();
        }
        // One exactly-sized immutable list: no ArrayList + List.copyOf copy
        // (VesperaPrincipal's List.copyOf keeps an immutable list as is).
        String[] out = new String[items instanceof Collection<?> sized ? Math.max(0, sized.size()) : 4];
        int count = 0;
        for (Object item : items) {
            if (grantedAuthorityType.isInstance(item)
                    && invoke(getAuthority, item) instanceof String value) {
                if (count == out.length) {
                    out = Arrays.copyOf(out, Math.max(4, count * 2));
                }
                out[count++] = value;
            }
        }
        switch (count) {
            case 0:
                return List.of();
            case 1:
                return List.of(out[0]);
            case 2:
                return List.of(out[0], out[1]);
            default:
                return List.of(count == out.length ? out : Arrays.copyOf(out, count));
        }
    }

    /** Calls a getter; anything it throws is wrapped, as {@code Method.invoke} did. */
    private static Object invoke(MethodHandle getter, Object target) {
        try {
            return (Object) getter.invokeExact(target);
        } catch (Throwable failure) {
            throw new IllegalStateException("could not read the principal's authorities", failure);
        }
    }

    /**
     * Whether {@code principal} is Spring Security's anonymous
     * authentication (servlet's {@code getUserPrincipal()} hides it; the
     * reactive exchange principal does not, so the reactive resolver skips it).
     *
     * <p>Compares the names along the principal's superclass chain instead of
     * loading the token class: a lookup that fails (a native image without a
     * reflection hint for it, a class loader that cannot see Spring Security)
     * would otherwise answer {@code false} and forward {@code "anonymousUser"}
     * as an authenticated principal. This check cannot fail open.
     */
    static boolean isAnonymous(Object principal) {
        for (Class<?> type = principal == null ? null : principal.getClass();
                type != null; type = type.getSuperclass()) {
            if (ANONYMOUS_TOKEN.equals(type.getName())) {
                return true;
            }
        }
        return false;
    }

    /** The class {@code name} if it is on the classpath, else {@code null}. */
    static Class<?> load(String name) {
        try {
            return Class.forName(name, false, SecurityAuthorities.class.getClassLoader());
        } catch (ClassNotFoundException | LinkageError absent) {
            return null;
        }
    }

    /** Public no-arg method {@code name} of {@code type}, or {@code null}. */
    static Method method(Class<?> type, String name) {
        if (type == null) {
            return null;
        }
        try {
            return type.getMethod(name);
        } catch (NoSuchMethodException absent) {
            return null;
        }
    }
}
