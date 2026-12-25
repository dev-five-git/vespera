package com.devfive.vespera.bridge;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.List;
import org.springframework.security.core.Authentication;
import org.springframework.security.core.GrantedAuthority;

/**
 * Reads the authorities of an authenticated principal when it is Spring
 * Security's {@code Authentication}. Shared by {@link ServletPrincipalResolver}
 * and {@link ExchangePrincipalResolver}; servlet- and WebFlux-free.
 *
 * <p>Spring Security arrives with the application, or does not: only
 * {@link Security} is linked against it, and nothing touches it unless
 * {@link #PRESENT}. Like {@link ReactorNettyRequest}, it looks nothing up by name.
 *
 * <p>Package-private: an internal collaborator of the principal resolvers.
 */
final class SecurityAuthorities {
    private SecurityAuthorities() {}

    private static final String ANONYMOUS_TOKEN =
            "org.springframework.security.authentication.AnonymousAuthenticationToken";

    /** Whether the application has what {@link Security} is linked against. */
    private static final boolean PRESENT = present();

    private static boolean present() {
        try {
            return Security.linked();
        } catch (LinkageError noSpringSecurity) {
            return false;
        }
    }

    /** Spring Security authorities of {@code principal} ({@code null}s skipped), or none. */
    static List<String> of(Object principal) {
        return PRESENT ? Security.authorities(principal) : List.of();
    }

    /**
     * Whether {@code principal} is Spring Security's anonymous
     * authentication (servlet's {@code getUserPrincipal()} hides it; the
     * reactive exchange principal does not, so the reactive resolver skips it).
     *
     * <p>Compares the names along the principal's superclass chain instead of
     * asking for the class: a token of a class loader the bridge does not see
     * would otherwise be forwarded as an authenticated principal named
     * {@code "anonymousUser"}. This check cannot fail open.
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

    /** The one class that is linked against Spring Security. No signature shows a type of it. */
    private static final class Security {
        private Security() {}

        /** {@code true}, or a {@link LinkageError} from the first of these classes the application lacks. */
        static boolean linked() {
            return new Class<?>[] {Authentication.class, GrantedAuthority.class}.length > 0;
        }

        static List<String> authorities(Object principal) {
            Collection<?> granted =
                    principal instanceof Authentication authentication ? authentication.getAuthorities() : null;
            if (granted == null) {
                return List.of();
            }
            // Spring Security's own tokens answer a list. By index, an iterator is one more object per request.
            List<?> items = granted instanceof List<?> list ? list : new ArrayList<>(granted);
            // One exactly-sized immutable list: no ArrayList + List.copyOf copy
            // (VesperaPrincipal's List.copyOf keeps an immutable list as is).
            String[] out = new String[items.size()];
            int count = 0;
            for (int i = 0; i < out.length; i++) {
                String value = items.get(i) instanceof GrantedAuthority authority ? authority.getAuthority() : null;
                if (value != null) {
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
    }
}
