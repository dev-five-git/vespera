package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.util.List;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;
import org.springdoc.api.AbstractOpenApiResource;

/**
 * springdoc keeps the hidden-controller list in one JVM-wide static list that
 * {@code addHiddenRestControllers} appends to. Every context that
 * instantiates {@link VesperaSpringdocAutoConfiguration} must not grow it
 * again for the same classes: a test suite that refreshes contexts would
 * otherwise accumulate duplicates (and every controller scan walks them).
 */
class VesperaSpringdocHiddenControllersTest {

    @SuppressWarnings("unchecked")
    private static List<Class<?>> hiddenList() throws Exception {
        Field field;
        try {
            field = AbstractOpenApiResource.class.getDeclaredField("HIDDEN_REST_CONTROLLERS");
        } catch (NoSuchFieldException absent) {
            // A springdoc line that renamed its internal list: nothing to observe.
            Assumptions.assumeTrue(false, "springdoc no longer keeps HIDDEN_REST_CONTROLLERS");
            throw absent;
        }
        field.setAccessible(true);
        return (List<Class<?>>) field.get(null);
    }

    private static long count(Class<?> type) throws Exception {
        return hiddenList().stream().filter(type::equals).count();
    }

    @Test
    void refreshingTheContextDoesNotGrowTheHiddenControllerList() throws Exception {
        new VesperaSpringdocAutoConfiguration();
        long proxy = count(VesperaProxyController.class);
        long docs = count(VesperaOpenApiDocsController.class);
        int size = hiddenList().size();
        assertTrue(proxy >= 1 && docs >= 1, "the proxy and the docs controller are hidden");

        for (int i = 0; i < 5; i++) {
            new VesperaSpringdocAutoConfiguration();
        }

        assertEquals(proxy, count(VesperaProxyController.class));
        assertEquals(docs, count(VesperaOpenApiDocsController.class));
        assertEquals(size, hiddenList().size());
    }
}
