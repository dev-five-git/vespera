package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Properties;
import java.util.TreeMap;
import java.util.TreeSet;
import org.junit.jupiter.api.Test;
import org.springframework.boot.autoconfigure.AutoConfiguration;
import org.springframework.boot.autoconfigure.AutoConfigureOrder;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnSingleCandidate;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWebApplication;
import org.springframework.core.annotation.MergedAnnotation;
import org.springframework.core.annotation.MergedAnnotations;
import org.springframework.core.type.classreading.SimpleMetadataReaderFactory;

/**
 * {@code META-INF/spring-autoconfigure-metadata.properties} is believed by Spring Boot without a
 * look at the classes: it says exactly what their annotations say, as Boot's own annotation
 * processor would have written it.
 */
class AutoConfigurationMetadataTest {

    private static final String IMPORTS =
            "META-INF/spring/org.springframework.boot.autoconfigure.AutoConfiguration.imports";

    /** The bridge's own copy of a resource other JARs have, too. */
    private static InputStream own(String resource) throws IOException {
        for (var urls = AutoConfigurationMetadataTest.class.getClassLoader().getResources(resource);
                urls.hasMoreElements(); ) {
            var url = urls.nextElement();
            try (InputStream in = url.openStream()) {
                if (new String(in.readAllBytes(), StandardCharsets.UTF_8).contains("com.devfive.vespera.bridge.")) {
                    return url.openStream();
                }
            }
        }
        throw new IllegalStateException("no " + resource + " of ours");
    }

    private static void add(Map<String, String> entries, String key, MergedAnnotation<?> annotation,
            String... attributes) {
        var values = new TreeSet<String>();
        for (String attribute : attributes) {
            if (annotation.isPresent()) {
                values.addAll(List.of(annotation.getStringArray(attribute)));
            }
        }
        if (!values.isEmpty()) {
            entries.put(key, String.join(",", values));
        }
    }

    /** What the annotations of the classes named in the imports file amount to. */
    private static Map<String, String> annotated() throws IOException {
        List<String> imports;
        try (InputStream in = own(IMPORTS)) {
            imports = new String(in.readAllBytes(), StandardCharsets.UTF_8).lines()
                    .map(String::trim).filter(line -> !line.isEmpty() && !line.startsWith("#")).toList();
        }
        assertFalse(imports.isEmpty());
        Map<String, String> entries = new TreeMap<>();
        for (String name : imports) {
            // Read, not loaded: a condition may name a class this classpath lacks.
            MergedAnnotations annotations = new SimpleMetadataReaderFactory()
                    .getMetadataReader(name).getAnnotationMetadata().getAnnotations();
            entries.put(name, "");
            add(entries, name + ".ConditionalOnClass",
                    annotations.get(ConditionalOnClass.class), "value", "name");
            add(entries, name + ".ConditionalOnBean",
                    annotations.get(ConditionalOnBean.class), "value", "type");
            assertFalse(annotations.isPresent(ConditionalOnSingleCandidate.class), "no entry for it here yet");
            assertFalse(annotations.isPresent(AutoConfigureOrder.class), "no entry for it here yet");
            MergedAnnotation<?> web = annotations.get(ConditionalOnWebApplication.class);
            if (web.isPresent()) {
                entries.put(name + ".ConditionalOnWebApplication", web.asAnnotationAttributes()
                        .get("type").toString());
            }
            add(entries, name + ".AutoConfigureBefore",
                    annotations.get(AutoConfiguration.class), "before", "beforeName");
            add(entries, name + ".AutoConfigureAfter",
                    annotations.get(AutoConfiguration.class), "after", "afterName");
        }
        return entries;
    }

    @Test
    void theMetadataSaysWhatTheAnnotationsSay() throws IOException {
        Properties file = new Properties();
        try (InputStream in = own("META-INF/spring-autoconfigure-metadata.properties")) {
            file.load(in);
        }
        Map<String, String> entries = new TreeMap<>();
        for (String key : file.stringPropertyNames()) {
            List<String> values = new ArrayList<>(new TreeSet<>(List.of(file.getProperty(key).split(","))));
            entries.put(key, String.join(",", values));
        }
        assertEquals(annotated(), entries);
    }
}
