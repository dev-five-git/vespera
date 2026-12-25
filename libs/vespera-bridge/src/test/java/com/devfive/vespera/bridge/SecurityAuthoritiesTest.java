package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.lang.reflect.Method;
import java.util.AbstractCollection;
import java.util.Arrays;
import java.util.Collection;
import java.util.Iterator;
import java.util.LinkedHashSet;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.springframework.security.authentication.TestingAuthenticationToken;
import org.springframework.security.authentication.UsernamePasswordAuthenticationToken;
import org.springframework.security.core.GrantedAuthority;
import org.springframework.security.core.authority.AuthorityUtils;
import org.springframework.security.core.authority.SimpleGrantedAuthority;

/** The authorities of Spring Security's own types, with Spring Security and in an application without it. */
class SecurityAuthoritiesTest {

    /** An authentication that answers {@code authorities} as they are: its superclass refuses a {@code null} among them. */
    private static Object granting(Collection<?> authorities) {
        return new TestingAuthenticationToken("alice", "secret") {
            @Override
            @SuppressWarnings("unchecked")
            public Collection<GrantedAuthority> getAuthorities() {
                return (Collection<GrantedAuthority>) authorities;
            }
        };
    }

    @Test
    void authoritiesAreReadInOrder() {
        String[] names = {"ROLE_USER", "ROLE_ADMIN", "SCOPE_read", "SCOPE_write", "FACTOR_PASSWORD"};
        for (int count = 0; count <= names.length; count++) {
            String[] some = Arrays.copyOf(names, count);
            assertEquals(List.of(some), SecurityAuthorities.of(UsernamePasswordAuthenticationToken.authenticated(
                    "alice", null, AuthorityUtils.createAuthorityList(some))));
        }
    }

    @Test
    void whatIsNoAuthorityIsLeftOut() {
        GrantedAuthority nameless = () -> null;
        assertEquals(List.of("A", "B", "C"), SecurityAuthorities.of(granting(Arrays.asList(
                new SimpleGrantedAuthority("A"), null, "not-an-authority", nameless,
                new SimpleGrantedAuthority("B"), new SimpleGrantedAuthority("C")))));
        assertEquals(List.of(), SecurityAuthorities.of(granting(null)));
        assertEquals(List.of(), SecurityAuthorities.of("alice"));
        assertEquals(List.of(), SecurityAuthorities.of(null));
    }

    /** An authentication of the application's own may keep its authorities in anything. */
    @Test
    void authoritiesInACollectionThatIsNoListAreRead() {
        assertEquals(List.of("A", "B"), SecurityAuthorities.of(granting(
                new LinkedHashSet<>(AuthorityUtils.createAuthorityList("A", "B")))));
        List<GrantedAuthority> five = AuthorityUtils.createAuthorityList("A", "B", "C", "D", "E");
        for (int before = 0; before <= five.size() + 1; before++) {
            int size = before;
            assertEquals(List.of("A", "B", "C", "D", "E"), SecurityAuthorities.of(granting(
                    new AbstractCollection<GrantedAuthority>() {
                        @Override
                        public Iterator<GrantedAuthority> iterator() {
                            return five.iterator();
                        }

                        @Override
                        public int size() {
                            return size;
                        }
                    })));
        }
    }

    @Test
    void withoutSpringSecurityThereAreNone() throws Exception {
        Class<?> bridge = WithoutLibrary.define(SecurityAuthorities.class, "org.springframework.security.");
        assertNotSame(SecurityAuthorities.class, bridge);
        assertThrows(ClassNotFoundException.class,
                () -> bridge.getClassLoader().loadClass(GrantedAuthority.class.getName()));
        Method of = bridge.getDeclaredMethod("of", Object.class);
        of.setAccessible(true);
        Object alice = new TestingAuthenticationToken("alice", "secret", "ROLE_USER");
        assertEquals(List.of(), of.invoke(null, alice));
        assertEquals(List.of("ROLE_USER"), SecurityAuthorities.of(alice));
    }
}
