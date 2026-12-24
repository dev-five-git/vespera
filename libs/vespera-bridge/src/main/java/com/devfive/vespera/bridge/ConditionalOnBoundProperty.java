package com.devfive.vespera.bridge;

import org.springframework.boot.autoconfigure.condition.ConditionMessage;
import org.springframework.boot.autoconfigure.condition.ConditionOutcome;
import org.springframework.boot.autoconfigure.condition.SpringBootCondition;
import org.springframework.boot.context.properties.bind.Binder;
import org.springframework.context.annotation.ConditionContext;
import org.springframework.context.annotation.Conditional;
import org.springframework.core.Ordered;
import org.springframework.core.annotation.MergedAnnotation;
import org.springframework.core.annotation.Order;
import org.springframework.core.type.AnnotatedTypeMetadata;

import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

/**
 * Matches when a {@code vespera.bridge.*} property is <em>bound to</em>
 * {@link #havingValue()}, so a bean is there exactly when
 * {@link VesperaBridgeProperties} says so. {@code @ConditionalOnProperty}
 * compares the text: {@code controller-enabled} written as {@code 1},
 * {@code yes} or {@code "true "} binds to {@code true}, yet left the proxy out.
 */
@Target({ElementType.TYPE, ElementType.METHOD})
@Retention(RetentionPolicy.RUNTIME)
@Conditional(ConditionalOnBoundProperty.OnBoundProperty.class)
@interface ConditionalOnBoundProperty {

    /** The property, without the {@code vespera.bridge} prefix. */
    String name();

    /** What it is bound to: a boolean, or an enum. */
    Class<?> type() default Boolean.class;

    /** The matching value; of an enum the constant, in either case. */
    String havingValue() default "true";

    /** Whether an absent property matches; a blank one is absent. */
    boolean matchIfMissing() default false;

    /** Evaluated like Boot's own property conditions: before the ones that look for beans. */
    @Order(Ordered.HIGHEST_PRECEDENCE + 40)
    final class OnBoundProperty extends SpringBootCondition {
        @Override
        public ConditionOutcome getMatchOutcome(ConditionContext context, AnnotatedTypeMetadata metadata) {
            MergedAnnotation<ConditionalOnBoundProperty> annotation =
                    metadata.getAnnotations().get(ConditionalOnBoundProperty.class);
            String property = "vespera.bridge." + annotation.getString("name");
            String wanted = annotation.getString("havingValue");
            // A value that does not bind is thrown from here as the BindException
            // the properties bean would fail with: Boot's failure analysis reads it.
            Object bound = Binder.get(context.getEnvironment()).bind(property, annotation.getClass("type"))
                    .orElse(null);
            return new ConditionOutcome(
                    bound == null ? annotation.getBoolean("matchIfMissing") : wanted.equalsIgnoreCase(bound.toString()),
                    ConditionMessage.forCondition(ConditionalOnBoundProperty.class, property + "=" + wanted)
                            .because(bound == null ? "it is not set" : "it is " + bound));
        }
    }
}
