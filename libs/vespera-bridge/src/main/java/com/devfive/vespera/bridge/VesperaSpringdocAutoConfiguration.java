package com.devfive.vespera.bridge;

import java.util.List;
import org.slf4j.LoggerFactory;
import org.springdoc.api.AbstractOpenApiResource;
import org.springdoc.core.customizers.OpenApiCustomizer;
import org.springdoc.core.models.GroupedOpenApi;
import org.springdoc.core.properties.SpringDocConfigProperties;
import org.springdoc.core.properties.SwaggerUiConfigProperties;
import org.springdoc.core.utils.SpringDocUtils;
import org.springframework.beans.factory.ListableBeanFactory;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.SmartInitializingSingleton;
import org.springframework.boot.autoconfigure.AutoConfiguration;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWebApplication;
import org.springframework.boot.context.properties.EnableConfigurationProperties;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.annotation.ImportRuntimeHints;

/**
 * springdoc-openapi integration: the Rust routes show up in the application's
 * Swagger UI.  This configuration is active only when springdoc
 * ({@code springdoc-openapi-starter-webmvc-api} / {@code -ui}, an optional
 * dependency of the bridge) is on the classpath and its api-docs are enabled.
 * The springdoc features (the document source and the group / merge modes)
 * additionally require {@code vespera.bridge.springdoc.enabled} not to be
 * {@code false}.
 *
 * <p>The Rust app must serve its document ({@code vespera!(spec_url =
 * "/openapi.json", ...)}); it is fetched in-process by the
 * {@link VesperaOpenApiSource} bean (replaceable).  Modes
 * ({@code vespera.bridge.springdoc.mode}):
 * <ul>
 *   <li>{@code group} (default) — {@link VesperaOpenApiDocsController} serves
 *       each documented app's document verbatim at
 *       {@code /v3/api-docs/vespera/<app>} and {@link VesperaSwaggerUiUrls}
 *       adds it to Swagger UI's definition dropdown;</li>
 *   <li>{@code merge} — {@link VesperaOpenApiMerger} merges the documents into
 *       springdoc's default document.</li>
 * </ul>
 *
 * <p>Either way the proxy's catch-all {@code /**} mapping is hidden from
 * springdoc's document. That hiding belongs to this outer configuration, not
 * to the {@code Integration} gate: it applies whenever this autoconfiguration
 * is active, even with {@code vespera.bridge.springdoc.enabled=false}, so the
 * catch-all never appears as an operation in the springdoc document.
 */
@AutoConfiguration(after = VesperaBridgeAutoConfiguration.class)
@ConditionalOnClass(name = {
        "org.springdoc.core.properties.SpringDocConfigProperties",
        "org.springframework.web.servlet.DispatcherServlet"})
@ConditionalOnWebApplication(type = ConditionalOnWebApplication.Type.SERVLET)
@ConditionalOnProperty(prefix = "springdoc.api-docs", name = "enabled", matchIfMissing = true)
@EnableConfigurationProperties(VesperaBridgeProperties.class)
@ImportRuntimeHints(VesperaSpringdocRuntimeHints.class)
public class VesperaSpringdocAutoConfiguration {

    public VesperaSpringdocAutoConfiguration() {
        // The proxy's `/**` catch-all is not an API operation. springdoc keeps the hidden
        // controllers in one JVM-wide list that every add appends to, so a class already
        // listed (an earlier context of this class loader) is not added again.
        for (Class<?> hidden : new Class<?>[] {VesperaProxyController.class, VesperaOpenApiDocsController.class}) {
            if (!AbstractOpenApiResource.isHiddenRestControllers(hidden)) {
                SpringDocUtils.getConfig().addHiddenRestControllers(hidden);
            }
        }
    }

    @Configuration(proxyBeanMethods = false)
    @ConditionalOnBoundProperty(name = "springdoc.enabled", matchIfMissing = true)
    static class Integration {

        /** Warns once at startup about spec-paths keys that unbracketed binding would share. */
        @Bean
        SmartInitializingSingleton vesperaSpecPathCollisionWarning(VesperaBridgeProperties props) {
            return () -> {
                for (String warning : props.getSpringdoc().specPathCollisions(documentedApps(props))) {
                    LoggerFactory.getLogger(VesperaSpringdocAutoConfiguration.class).warn(warning);
                }
            };
        }

        @Bean
        @ConditionalOnMissingBean
        VesperaOpenApiSource vesperaOpenApiSource(VesperaBridgeProperties props) {
            VesperaSpringdocProperties springdoc = props.getSpringdoc();
            return VesperaOpenApiSource.inProcess(springdoc::specPathFor);
        }

        @Bean
        @ConditionalOnBoundProperty(name = "springdoc.mode", type = VesperaSpringdocProperties.Mode.class,
                havingValue = "group", matchIfMissing = true)
        @ConditionalOnMissingBean
        VesperaOpenApiDocsController vesperaOpenApiDocsController(
                VesperaOpenApiSource source, VesperaBridgeProperties props) {
            return new VesperaOpenApiDocsController(source, documentedApps(props));
        }

        /** Maps the docs controller at the normalised {@code <docs-path>/{app}}. */
        @Bean
        @ConditionalOnBoundProperty(name = "springdoc.mode", type = VesperaSpringdocProperties.Mode.class,
                havingValue = "group", matchIfMissing = true)
        VesperaOpenApiDocsMapping vesperaOpenApiDocsMapping(
                ListableBeanFactory beans, ObjectProvider<VesperaOpenApiDocsController> controller,
                VesperaBridgeProperties props) {
            return new VesperaOpenApiDocsMapping(beans, controller, props.getSpringdoc());
        }

        /** Lists the {@code group}-mode documents in Swagger UI (when springdoc's UI is present). */
        @Bean
        @ConditionalOnBoundProperty(name = "springdoc.mode", type = VesperaSpringdocProperties.Mode.class,
                havingValue = "group", matchIfMissing = true)
        @ConditionalOnClass(name = "org.springdoc.core.properties.SwaggerUiConfigProperties")
        SmartInitializingSingleton vesperaSwaggerUiUrls(
                VesperaBridgeProperties props,
                ObjectProvider<SwaggerUiConfigProperties> swaggerUi,
                ObjectProvider<SpringDocConfigProperties> springDoc,
                ObjectProvider<GroupedOpenApi> groups) {
            return () -> {
                SwaggerUiConfigProperties ui = swaggerUi.getIfAvailable();
                SpringDocConfigProperties config = springDoc.getIfAvailable();
                if (ui == null || config == null) {
                    return;
                }
                boolean hasGroups = groups.stream().findAny().isPresent()
                        || (config.getGroupConfigs() != null && !config.getGroupConfigs().isEmpty());
                VesperaSwaggerUiUrls.register(ui, config, hasGroups, props.getSpringdoc(), documentedApps(props));
            };
        }

        @Bean
        @ConditionalOnBoundProperty(name = "springdoc.mode", type = VesperaSpringdocProperties.Mode.class,
                havingValue = "merge")
        @ConditionalOnMissingBean(name = "vesperaOpenApiCustomizer")
        OpenApiCustomizer vesperaOpenApiCustomizer(VesperaOpenApiSource source, VesperaBridgeProperties props,
                ObjectProvider<SpringDocConfigProperties> springDoc) {
            SpringDocConfigProperties config = springDoc.getIfAvailable();
            return new VesperaOpenApiMerger(source, documentedApps(props), props.proxyPathPatterns(),
                    props.getAppHeader(), config != null && !config.isOpenapi31());
        }

        private static List<String> documentedApps(VesperaBridgeProperties props) {
            return props.getSpringdoc().documentedApps(props.getExposedApps());
        }
    }
}
