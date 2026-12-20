package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;

import org.junit.jupiter.api.Test;
import org.springframework.util.ClassUtils;

/**
 * Pins the swagger-core line each test task runs on, so the springdoc tests
 * really cover both: {@code test} / {@code testBoot3} on swagger-core 2.2.x
 * (Jackson 2), {@code testSwaggerCore3} (system property
 * {@code vespera.test.swaggerCoreMajor=3}) on swagger-core 3 (Jackson 3) with no
 * Jackson 2 databind at all.
 */
class SwaggerCoreLineTest {

    @Test
    void theTaskRunsTheSwaggerCoreLineItIsMeantFor() throws Exception {
        boolean swaggerCore3 = "3".equals(System.getProperty("vespera.test.swaggerCoreMajor"));
        String mapperType = Class.forName(SwaggerJson31.JSON31).getMethod("mapper").getReturnType().getName();
        assertEquals(SwaggerJson31.MAPPER_TYPES.get(swaggerCore3 ? 1 : 0), mapperType);
        if (swaggerCore3) {
            assertFalse(ClassUtils.isPresent(SwaggerJson31.MAPPER_TYPES.get(0), getClass().getClassLoader()),
                    "Jackson 2 databind must not be on the swagger-core 3 classpath");
        }
    }
}
