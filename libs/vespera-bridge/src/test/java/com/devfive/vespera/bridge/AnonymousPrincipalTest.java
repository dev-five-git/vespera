package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.Principal;
import java.time.Duration;
import java.util.List;
import javax.tools.JavaCompiler;
import javax.tools.ToolProvider;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.security.authentication.AnonymousAuthenticationToken;
import org.springframework.security.authentication.TestingAuthenticationToken;
import org.springframework.security.core.authority.AuthorityUtils;
import reactor.core.publisher.Mono;

/**
 * The anonymous-principal check must fail closed: the reactive resolver
 * skips Spring Security's {@code "anonymousUser"} instead of forwarding it as
 * an authenticated principal, also when its class is one the bridge does not
 * see.
 *
 * <p>For that a stand-in {@code AnonymousAuthenticationToken} (and a subclass)
 * is compiled at test time into a class loader of its own, next to Spring
 * Security's that the bridge sees.
 */
class AnonymousPrincipalTest {

    @TempDir
    static Path classes;

    private static final String TOKEN = AnonymousAuthenticationToken.class.getName();

    private static URLClassLoader tokens;

    @BeforeAll
    static void compileTokenStandIns() throws Exception {
        Path src = classes.resolve("src");
        Path token = src.resolve("org/springframework/security/authentication/AnonymousAuthenticationToken.java");
        Path custom = src.resolve("demo/CustomAnonymousToken.java");
        Files.createDirectories(token.getParent());
        Files.createDirectories(custom.getParent());
        Files.writeString(token, """
                package org.springframework.security.authentication;
                public class AnonymousAuthenticationToken implements java.security.Principal {
                    public String getName() { return "anonymousUser"; }
                }
                """, StandardCharsets.UTF_8);
        Files.writeString(custom, """
                package demo;
                public class CustomAnonymousToken
                        extends org.springframework.security.authentication.AnonymousAuthenticationToken {}
                """, StandardCharsets.UTF_8);
        Path out = classes.resolve("out");
        Files.createDirectories(out);
        JavaCompiler javac = ToolProvider.getSystemJavaCompiler();
        assertNotNull(javac, "tests need a JDK");
        assertEquals(0, javac.run(null, null, null, "-d", out.toString(), token.toString(), custom.toString()));
        tokens = new URLClassLoader(new java.net.URL[] {out.toUri().toURL()}, ClassLoader.getPlatformClassLoader());
    }

    @AfterAll
    static void closeLoader() throws Exception {
        tokens.close();
    }

    private static Object instance(String className) throws Exception {
        return Class.forName(className, true, tokens).getDeclaredConstructor().newInstance();
    }

    /** Spring Security's own token, a stand-in from another class loader and a subclass of that. */
    private static List<Principal> anonymous() throws Exception {
        Principal own = new AnonymousAuthenticationToken(
                "key", "anonymousUser", AuthorityUtils.createAuthorityList("ROLE_ANONYMOUS"));
        Principal other = (Principal) instance(TOKEN);
        assertNotSame(own.getClass(), other.getClass());
        return List.of(own, other, (Principal) instance("demo.CustomAnonymousToken"));
    }

    @Test
    void anonymousTokenIsRecognisedByNameAlongTheSuperclassChain() throws Exception {
        for (Principal token : anonymous()) {
            assertTrue(SecurityAuthorities.isAnonymous(token), token.getClass().toString());
        }
        assertFalse(SecurityAuthorities.isAnonymous(new TestingAuthenticationToken("alice", "secret")));
        assertFalse(SecurityAuthorities.isAnonymous((Principal) () -> "alice"));
        assertFalse(SecurityAuthorities.isAnonymous("anonymousUser"));
        assertFalse(SecurityAuthorities.isAnonymous(null));
    }

    @Test
    void reactiveResolverForwardsNoAnonymousPrincipal() throws Exception {
        ExchangePrincipalResolver resolver = new ExchangePrincipalResolver();
        for (Principal token : anonymous()) {
            MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.get("/me"));
            assertNull(resolver.resolvePrincipal(exchange.mutate().principal(Mono.just(token)).build())
                    .block(Duration.ofSeconds(5)), token.getClass() + " must not be forwarded");
        }
        Principal alice = () -> "alice";
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.get("/me"));
        assertEquals(VesperaPrincipal.of("alice"),
                resolver.resolvePrincipal(exchange.mutate().principal(Mono.just(alice)).build())
                        .block(Duration.ofSeconds(5)));
    }
}
