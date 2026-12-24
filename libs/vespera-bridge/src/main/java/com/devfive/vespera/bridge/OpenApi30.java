package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.OpenApiJson.asArray;
import static com.devfive.vespera.bridge.OpenApiJson.asObject;

import com.devfive.vespera.bridge.OpenApiJson.JsonNumber;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Says in OpenAPI 3.0 what a Rust document says in 3.1, for a springdoc document of that version
 * ({@code springdoc.api-docs.version=openapi_3_0}): swagger's 3.0 model knows neither a list of
 * types nor {@code null} as one, and drops what it does not know.
 *
 * <p>A schema accepts the same values afterwards, but for two things 3.0 has no words for: a tuple
 * ({@code prefixItems}) becomes an array of any of its elements' schemas, and
 * {@code propertyNames} is lost.
 *
 * <p>A reference that may be {@code null} becomes {@code nullable} next to an {@code allOf} of it,
 * the form client generators read; to the letter, 3.0.3 heeds {@code nullable} only next to a
 * {@code type}.
 *
 * <p>A schema that accepts anything ends as {@code true}: from <code>{}</code>, or any schema
 * without a type, swagger's 3.0 mapper makes an object.
 */
final class OpenApi30 {

    private OpenApi30() {
    }

    /** Rewrite every schema below {@code node}, an object {@link VesperaOpenApiMerger} walks as {@code mode}. */
    static void convert(Object node, int mode) {
        Map<String, Object> object = asObject(node);
        List<Object> array = asArray(node);
        if (object != null) {
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String key = entry.getKey();
                Object value = entry.getValue();
                if (mode == VesperaOpenApiMerger.KEYWORDS && "schema".equals(key)) {
                    entry.setValue(schema(value));
                } else if (mode == VesperaOpenApiMerger.KEYWORDS && "schemas".equals(key)) {
                    convertValues(value);
                } else if (VesperaOpenApiMerger.keysAreNames(mode)
                        || !VesperaOpenApiMerger.isDataKeyword(mode, key, value)) {
                    convert(value, VesperaOpenApiMerger.valueMode(mode, key));
                }
            }
        } else if (array != null) {
            for (Object element : array) {
                convert(element, VesperaOpenApiMerger.KEYWORDS);
            }
        }
    }

    /** {@code node}, a component of {@code section}. */
    static Object component(String section, Object node) {
        if ("schemas".equals(section)) {
            return schema(node);
        }
        convert(node, "links".equals(section) ? VesperaOpenApiMerger.LINK : VesperaOpenApiMerger.KEYWORDS);
        return node;
    }

    /** {@code node}, a schema, rewritten in place where it can be. */
    static Object schema(Object node) {
        Map<String, Object> schema = asObject(node);
        if (schema == null) {
            return Boolean.FALSE.equals(node) ? schema(object("not", Boolean.TRUE)) : node;
        }
        boolean nullable = withoutNull(schema, "anyOf") | withoutNull(schema, "oneOf") | singleType(schema);
        if (nullable) {
            schema.put("nullable", Boolean.TRUE);
        }
        if (schema.containsKey("const")) {
            schema.put("enum", list(schema.remove("const")));
        }
        List<Object> examples = asArray(schema.remove("examples"));
        if (examples != null && !examples.isEmpty()) {
            schema.putIfAbsent("example", examples.get(0));
        }
        exclusive(schema, "exclusiveMinimum", "minimum", 1);
        exclusive(schema, "exclusiveMaximum", "maximum", -1);
        items(schema);
        if (schema.size() > 1 && schema.containsKey("$ref")) {
            require(schema, object("$ref", schema.remove("$ref"))); // 3.0 ignores what stands next to it
        }

        convertValues(schema.get("properties"));
        convertElements(schema.get("allOf"));
        convertElements(schema.get("anyOf"));
        convertElements(schema.get("oneOf"));
        for (String key : List.of("items", "not", "additionalProperties")) {
            if (asObject(schema.get(key)) != null) {
                schema.put(key, schema(schema.get(key)));
            }
        }
        if (schema.isEmpty()) {
            return Boolean.TRUE;
        }
        if (!schema.containsKey("type") && !schema.containsKey("$ref") && !schema.containsKey("allOf")
                && !schema.containsKey("anyOf") && !schema.containsKey("oneOf")) {
            require(schema, Boolean.TRUE);
        }
        return schema;
    }

    private static void convertValues(Object schemas) {
        Map<String, Object> named = asObject(schemas);
        if (named != null) {
            for (Map.Entry<String, Object> entry : named.entrySet()) {
                entry.setValue(schema(entry.getValue()));
            }
        }
    }

    private static void convertElements(Object schemas) {
        List<Object> list = asArray(schemas);
        if (list != null) {
            list.replaceAll(OpenApi30::schema);
        }
    }

    /**
     * Take {@code null} out of the alternatives {@code key}; returns whether it was one. (Where two
     * of a {@code oneOf} accept {@code null}, the schema rejects it: not a case to keep.)
     */
    private static boolean withoutNull(Map<String, Object> schema, String key) {
        List<Object> alternatives = asArray(schema.get(key));
        if (alternatives == null || !alternatives.removeIf(OpenApi30::isNull)) {
            return false;
        }
        if (alternatives.size() < 2) {
            schema.remove(key);
            if (alternatives.isEmpty()) {
                schema.put("enum", list(null));
            } else {
                require(schema, alternatives.get(0));
            }
        }
        return true;
    }

    /** Whether {@code node} is a schema for {@code null} alone. */
    private static boolean isNull(Object node) {
        Object type = asObject(node) == null ? null : asObject(node).get("type");
        return "null".equals(type) || list("null").equals(type);
    }

    /** One {@code type} instead of a list; returns whether {@code null} was one of them. */
    private static boolean singleType(Map<String, Object> schema) {
        List<Object> types = "null".equals(schema.get("type")) ? list("null") : asArray(schema.get("type"));
        if (types == null) {
            return false;
        }
        List<Object> named = new ArrayList<>(types);
        boolean nullable = named.remove("null");
        if (named.size() == 1) {
            schema.put("type", named.get(0));
            return nullable;
        }
        schema.remove("type");
        if (named.isEmpty()) {
            schema.put("enum", list(null));
        } else {
            named.replaceAll(type -> object("type", type));
            require(schema, object("anyOf", named));
        }
        return nullable;
    }

    /** The bound itself instead of a second one: {@code minimum: 5, exclusiveMinimum: true}. */
    private static void exclusive(Map<String, Object> schema, String exclusive, String inclusive, int tighter) {
        if (schema.get(exclusive) instanceof JsonNumber bound) {
            if (schema.get(inclusive) instanceof JsonNumber other && bound.value() != null && other.value() != null
                    && bound.value().compareTo(other.value()) * tighter < 0) {
                schema.remove(exclusive); // the other one says more
            } else {
                schema.put(inclusive, bound);
                schema.put(exclusive, Boolean.TRUE);
            }
        }
    }

    /** One schema for every element, which 3.0 wants an array to have. */
    private static void items(Map<String, Object> schema) {
        List<Object> tuple = asArray(schema.remove("prefixItems"));
        if (tuple != null) {
            boolean closed = Boolean.FALSE.equals(schema.get("items"));
            JsonNumber size = new JsonNumber(Integer.toString(tuple.size()));
            if (closed && !(schema.get("maxItems") instanceof JsonNumber)) {
                schema.put("maxItems", size);
            }
            closed |= schema.get("maxItems") instanceof JsonNumber max && max.value() != null
                    && max.value().compareTo(size.value()) <= 0;
            List<Object> elements = new ArrayList<>();
            for (Object element : tuple) {
                if (!elements.contains(element)) {
                    elements.add(element);
                }
            }
            if (!closed || elements.isEmpty()) { // an empty tuple has no element to describe
                Object rest = schema.get("items");
                elements.add(rest == null || closed ? Boolean.TRUE : rest);
            }
            schema.put("items", elements.size() == 1 ? elements.get(0) : object("anyOf", elements));
        }
        if ("array".equals(schema.get("type"))) {
            schema.putIfAbsent("items", Boolean.TRUE);
        }
    }

    /** Add {@code other} to what a value of {@code schema} must match. */
    private static void require(Map<String, Object> schema, Object other) {
        List<Object> all = asArray(schema.get("allOf"));
        if (all == null) {
            all = new ArrayList<>();
            schema.put("allOf", all);
        }
        all.add(other);
    }

    private static Map<String, Object> object(String key, Object value) {
        Map<String, Object> object = new LinkedHashMap<>();
        object.put(key, value);
        return object;
    }

    private static List<Object> list(Object value) {
        return new ArrayList<>(Collections.singletonList(value));
    }
}
