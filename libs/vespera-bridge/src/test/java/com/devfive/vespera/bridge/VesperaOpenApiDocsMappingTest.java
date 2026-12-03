package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import java.util.List;
import java.util.stream.Collectors;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.beans.factory.support.DefaultListableBeanFactory;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerMapping;

/**
 * {@link VesperaOpenApiDocsMapping} when the docs endpoint cannot be mapped: it
 * says why (one WARN) instead of leaving the Swagger UI definitions to answer 404
 * without a log line.
 */
class VesperaOpenApiDocsMappingTest {

    private final DefaultListableBeanFactory beans = new DefaultListableBeanFactory();
    private final ListAppender<ILoggingEvent> logged = new ListAppender<>();
    private final Logger logger = (Logger) LoggerFactory.getLogger(VesperaOpenApiDocsMapping.class);

    @BeforeEach
    void captureWarnings() {
        logged.start();
        logger.addAppender(logged);
    }

    @AfterEach
    void stopCapturing() {
        logger.detachAppender(logged);
    }

    private VesperaOpenApiDocsMapping mapping() {
        return new VesperaOpenApiDocsMapping(beans, beans.getBeanProvider(VesperaOpenApiDocsController.class),
                new VesperaSpringdocProperties());
    }

    private static VesperaOpenApiDocsController docsController() {
        return new VesperaOpenApiDocsController(app -> null, List.of("_default"));
    }

    private List<String> warnings() {
        return logged.list.stream()
                .filter(event -> event.getLevel() == Level.WARN)
                .map(ILoggingEvent::getFormattedMessage)
                .collect(Collectors.toList());
    }

    @Test
    void severalDocsControllersWarnNamingTheController() {
        beans.registerSingleton("first", docsController());
        beans.registerSingleton("second", docsController());
        beans.registerSingleton("mapping", new RequestMappingHandlerMapping());

        mapping().afterSingletonsInstantiated();

        List<String> warned = warnings();
        assertEquals(1, warned.size(), warned.toString());
        assertTrue(warned.get(0).contains("/v3/api-docs/vespera/{app}"), warned.get(0));
        assertTrue(warned.get(0).contains("VesperaOpenApiDocsController"), warned.get(0));
    }

    @Test
    void severalMappingsWithoutTheDefaultNameWarnNamingTheMapping() {
        beans.registerSingleton("controller", docsController());
        beans.registerSingleton("first", new RequestMappingHandlerMapping());
        beans.registerSingleton("second", new RequestMappingHandlerMapping());

        mapping().afterSingletonsInstantiated();

        List<String> warned = warnings();
        assertEquals(1, warned.size(), warned.toString());
        assertTrue(warned.get(0).contains("RequestMappingHandlerMapping"), warned.get(0));
    }
}
