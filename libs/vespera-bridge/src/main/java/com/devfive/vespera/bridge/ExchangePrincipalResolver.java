package com.devfive.vespera.bridge;

import org.springframework.web.server.ServerWebExchange;
import reactor.core.publisher.Mono;

import java.security.Principal;
import java.util.Map;
import java.util.function.Function;

/**
 * Default {@link ReactivePrincipalResolver}: forwards
 * {@link ServerWebExchange#getPrincipal()} with its name. With Spring
 * Security WebFlux that is the {@code Authentication} of the
 * {@code ReactiveSecurityContextHolder} (its exchange wrapper resolves
 * {@code getPrincipal()} from the security context); its
 * {@code getAuthorities()} are forwarded as the principal's authorities, as
 * {@link ServletPrincipalResolver} does, without a dependency of the bridge
 * on Spring Security. Anonymous requests (no principal, or Spring Security's
 * {@code AnonymousAuthenticationToken}) forward nothing.
 */
public final class ExchangePrincipalResolver implements ReactivePrincipalResolver {

    private static final Function<Principal, VesperaPrincipal> TO_VESPERA = ExchangePrincipalResolver::toVespera;

    /** Resolver that uses Spring Security when its own class loader has it. */
    public ExchangePrincipalResolver() {}

    @Override
    public Mono<VesperaPrincipal> resolvePrincipal(ServerWebExchange exchange) {
        Mono<Principal> principal = exchange.getPrincipal();
        // Without authentication an exchange answers the constant Mono.empty(): nothing to map.
        // mapNotNull: an anonymous principal maps to null = empty, without a Mono per request.
        return principal == Mono.<Principal>empty() ? Mono.empty() : principal.mapNotNull(TO_VESPERA);
    }

    /** The forwarded principal, or {@code null} for an anonymous one. */
    private static VesperaPrincipal toVespera(Principal principal) {
        String name = principal.getName();
        return name == null || SecurityAuthorities.isAnonymous(principal)
                ? null
                : new VesperaPrincipal(name, SecurityAuthorities.of(principal), Map.of());
    }
}
