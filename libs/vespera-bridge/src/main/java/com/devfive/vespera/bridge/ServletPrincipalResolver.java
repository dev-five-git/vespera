package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import java.security.Principal;
import java.util.Map;

/**
 * Default {@link PrincipalResolver}: forwards
 * {@link HttpServletRequest#getUserPrincipal()} (the principal the servlet
 * container, or Spring Security's request wrapper, authenticated) with its
 * {@link Principal#getName() name}.
 *
 * <p>When Spring Security is on the classpath and the principal is an
 * {@code org.springframework.security.core.Authentication}, its
 * {@code getAuthorities()} are forwarded as the principal's authorities
 * (each {@code GrantedAuthority#getAuthority()}; {@code null}s skipped).
 * The bridge itself does not depend on Spring Security. Anonymous requests
 * (no user principal) forward nothing.
 *
 * <p>WebFlux applications use {@link ExchangePrincipalResolver}.
 */
public final class ServletPrincipalResolver implements PrincipalResolver {

    /** Resolver that uses Spring Security when its own class loader has it. */
    public ServletPrincipalResolver() {}

    @Override
    public VesperaPrincipal resolvePrincipal(HttpServletRequest request) {
        Principal principal = request.getUserPrincipal();
        String name = principal == null ? null : principal.getName();
        if (name == null) {
            return null;
        }
        return new VesperaPrincipal(name, SecurityAuthorities.of(principal), Map.of());
    }
}
