package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.util.Set;
import java.util.TreeSet;
import org.junit.jupiter.api.Test;

/**
 * The address-taking natives of {@link DirectStash} are an arbitrary native
 * read/write primitive (the Rust side cannot validate an address), so they
 * must stay unreachable from outside the bridge's package: this test fails
 * when one is widened, when the class becomes public, or when a public bridge
 * method starts taking a raw address.
 */
class DirectStashVisibilityTest {

    @Test
    void theAddressTakingNativesStayPackagePrivate() {
        assertFalse(Modifier.isPublic(DirectStash.class.getModifiers()), "DirectStash must not be public");
        assertFalse(Modifier.isProtected(DirectStash.class.getModifiers()));
        Set<String> natives = new TreeSet<>();
        for (Method method : DirectStash.class.getDeclaredMethods()) {
            if (!Modifier.isNative(method.getModifiers())) {
                continue;
            }
            natives.add(method.getName());
            assertFalse(Modifier.isPublic(method.getModifiers()), method + " must not be public");
            assertFalse(Modifier.isProtected(method.getModifiers()), method + " must not be protected");
        }
        assertEquals(Set.of("address0", "dispatchResumableAt0", "fetchAt0", "stream0", "discard0"), natives,
                "a new native here needs the same review (and GraalVM metadata)");
        assertTrue(Modifier.isFinal(DirectStash.class.getModifiers()), "no subclass can re-export them");
        for (Method method : BridgeThreadState.class.getDeclaredMethods()) {
            assertFalse(Modifier.isPublic(method.getModifiers()) && method.getName().contains("Address"),
                    method + " would hand out a cached native address");
        }
        assertFalse(Modifier.isPublic(BridgeThreadState.class.getModifiers()));
    }

    /** No public method of the public facade takes or returns a raw address next to a length. */
    @Test
    void noPublicBridgeMethodTakesARawAddress() {
        for (Method method : VesperaBridge.class.getDeclaredMethods()) {
            if (!Modifier.isPublic(method.getModifiers())) {
                continue;
            }
            String name = method.getName().toLowerCase(java.util.Locale.ROOT);
            assertFalse(name.contains("address") || name.endsWith("at0"), method.toString());
        }
    }
}
