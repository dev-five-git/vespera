package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.OpenApiJson.asArray;
import static com.devfive.vespera.bridge.OpenApiJson.asObject;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.OpenApiJson.JsonNumber;
import io.swagger.v3.oas.models.OpenAPI;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.SpringBootConfiguration;
import org.springframework.boot.autoconfigure.EnableAutoConfiguration;
import org.springframework.context.annotation.Bean;

/**
 * Merge mode with {@code springdoc.api-docs.version=openapi_3_0}: the Rust document is 3.1, and
 * swagger's 3.0 model drops what it does not know, first of all every {@code type}.
 */
@ExtendWith(NativeConfigReset.class)
class VesperaSpringdocOpenApi30Test {

    private static final String SPEC = """
            {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1"},
             "paths": {"/rust/items/{id}": {"get": {"operationId": "item",
               "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}}],
               "responses": {"200": {"description": "ok", "content": {"application/json":
                 {"schema": {"type": ["array", "null"], "items": {"$ref": "#/components/schemas/Item"}}}}}}}}},
             "components": {"schemas": {
               "Item": {"type": "object", "properties": {
                 "name": {"type": ["string", "null"]},
                 "owner": {"description": "whose", "anyOf": [{"$ref": "#/components/schemas/User"}, {"type": "null"}]},
                 "extra": {}}},
               "User": {"type": "object", "properties": {"age": {"type": "integer", "exclusiveMinimum": 0}}}}}}
            """;

    @SpringBootConfiguration
    @EnableAutoConfiguration
    static class App {
        @Bean
        VesperaOpenApiSource spec() {
            return app -> SPEC.getBytes(StandardCharsets.UTF_8);
        }
    }

    private static Object json(String text) {
        return OpenApiJson.parse(text);
    }

    @Test
    void theRustSchemasKeepTheirTypes() throws Exception {
        try (var ctx = new SpringApplication(App.class).run("--server.port=0",
                "--vespera.bridge.springdoc.mode=merge", "--springdoc.api-docs.version=openapi_3_0")) {
            String port = ctx.getEnvironment().getProperty("local.server.port");
            String body = HttpClient.newHttpClient().send(HttpRequest.newBuilder(
                    URI.create("http://127.0.0.1:" + port + "/v3/api-docs")).build(),
                    HttpResponse.BodyHandlers.ofString()).body();
            Map<String, Object> doc = asObject(json(body));
            assertEquals("3.0.1", doc.get("openapi"));
            assertEquals(json("""
                    {"Item": {"type": "object", "properties": {
                       "name": {"type": "string", "nullable": true},
                       "owner": {"description": "whose", "nullable": true,
                                 "allOf": [{"$ref": "#/components/schemas/User"}]},
                       "extra": {}}},
                     "User": {"type": "object", "properties": {
                       "age": {"type": "integer", "minimum": 0, "exclusiveMinimum": true}}}}
                    """), asObject(doc.get("components")).get("schemas"), body);
            Map<String, Object> get = asObject(asObject(asObject(doc.get("paths")).get("/rust/items/{id}")).get("get"));
            assertEquals(json("{\"type\": \"integer\"}"),
                    asObject(asArray(get.get("parameters")).get(0)).get("schema"));
            assertTrue(OpenApiJson.write(get.get("responses")).contains("\"nullable\":true"), body);
        }
    }

    @ParameterizedTest(name = "{0}")
    @CsvSource(delimiter = '|', quoteCharacter = '`', value = {
            "{\"type\": [\"string\", \"null\"], \"maxLength\": 3} | {\"type\": \"string\", \"maxLength\": 3, \"nullable\": true}",
            "{\"type\": [\"string\"]}                             | {\"type\": \"string\"}",
            "{\"type\": \"null\"}                                 | {\"enum\": [null], \"nullable\": true, \"allOf\": [true]}",
            "{\"type\": [\"string\", \"integer\", \"null\"]}      | {\"allOf\": [{\"anyOf\": [{\"type\": \"string\"}, {\"type\": \"integer\"}]}], \"nullable\": true}",
            "{\"const\": \"a\"}                                   | {\"enum\": [\"a\"], \"allOf\": [true]}",
            "{\"type\": \"string\", \"examples\": [\"a\", \"b\"]} | {\"type\": \"string\", \"example\": \"a\"}",
            "{\"type\": \"integer\", \"exclusiveMaximum\": 9, \"maximum\": 5} | {\"type\": \"integer\", \"maximum\": 5}",
            "{\"type\": \"integer\", \"exclusiveMaximum\": 5, \"maximum\": 5} | {\"type\": \"integer\", \"maximum\": 5, \"exclusiveMaximum\": true}",
            "{\"type\": \"array\"}                                | {\"type\": \"array\", \"items\": true}",
            "{\"type\": \"array\", \"prefixItems\": [{\"type\": \"string\"}, {\"type\": \"string\"}], \"items\": false} | {\"type\": \"array\", \"maxItems\": 2, \"items\": {\"type\": \"string\"}}",
            "{\"type\": \"array\", \"prefixItems\": [{\"type\": \"string\"}]} | {\"type\": \"array\", \"items\": {\"anyOf\": [{\"type\": \"string\"}, true]}}",
            "{\"type\": \"array\", \"prefixItems\": [], \"minItems\": 0, \"maxItems\": 0} | {\"type\": \"array\", \"minItems\": 0, \"maxItems\": 0, \"items\": true}",
            "{\"type\": \"array\", \"prefixItems\": [], \"items\": false} | {\"type\": \"array\", \"maxItems\": 0, \"items\": true}",
            "{\"$ref\": \"#/components/schemas/A\", \"description\": \"d\"} | {\"description\": \"d\", \"allOf\": [{\"$ref\": \"#/components/schemas/A\"}]}",
            "{\"description\": \"anything\"}                      | {\"description\": \"anything\", \"allOf\": [true]}",
            "false                                                | {\"not\": true, \"allOf\": [true]}",
            "{\"type\": \"object\", \"additionalProperties\": {}} | {\"type\": \"object\", \"additionalProperties\": true}",
    })
    void aSchemaIsSaidInTheWordsOf30(String schema31, String schema30) {
        assertEquals(json(schema30), OpenApi30.schema(json(schema31)));
    }

    // ------------------------------------------------------------------ the same values are accepted

    /** Whether {@code schema} accepts {@code value}: JSON Schema 2020-12, or OpenAPI 3.0.3 with {@code nullable}. */
    private static boolean accepts(Object schema, Object value, Map<String, Object> named, boolean v30) {
        if (schema instanceof Boolean any) {
            return any;
        }
        Map<String, Object> s = asObject(schema);
        if (v30 && value == null && Boolean.TRUE.equals(s.get("nullable"))) {
            return !s.containsKey("enum") || asArray(s.get("enum")).contains(null);
        }
        if (s.get("$ref") instanceof String ref
                && !accepts(named.get(ref.substring(ref.lastIndexOf('/') + 1)), value, named, v30)) {
            return false;
        }
        if (s.containsKey("type")) {
            List<Object> types = s.get("type") instanceof String one ? List.of(one) : asArray(s.get("type"));
            assertTrue(!v30 || s.get("type") instanceof String && !"null".equals(s.get("type")), () -> "3.0: " + s);
            if (types.stream().noneMatch(type -> isOf((String) type, value))) {
                return false;
            }
        }
        if (s.containsKey("enum") && !asArray(s.get("enum")).contains(value)
                || s.containsKey("const") && !java.util.Objects.equals(s.get("const"), value)) {
            return false;
        }
        for (String key : new String[] {"allOf", "anyOf", "oneOf"}) {
            if (asArray(s.get(key)) != null) {
                assertTrue(!asArray(s.get(key)).isEmpty(), () -> "an empty " + key + ": " + s);
                long matching = asArray(s.get(key)).stream().filter(one -> accepts(one, value, named, v30)).count();
                if (key.equals("allOf") ? matching < asArray(s.get(key)).size()
                        : key.equals("anyOf") ? matching == 0 : matching != 1) {
                    return false;
                }
            }
        }
        if (s.containsKey("not") && accepts(s.get("not"), value, named, v30)) {
            return false;
        }
        if (value instanceof JsonNumber number) {
            return within(s, number, "minimum", "exclusiveMinimum", 1) && within(s, number, "maximum", "exclusiveMaximum", -1);
        }
        if (value instanceof String text) {
            return (!(s.get("minLength") instanceof JsonNumber min) || text.length() >= min.value().intValue())
                    && (!(s.get("maxLength") instanceof JsonNumber max) || text.length() <= max.value().intValue());
        }
        if (asArray(value) != null) {
            return elements(s, asArray(value), named, v30);
        }
        return asObject(value) == null || properties(s, asObject(value), named, v30);
    }

    private static boolean isOf(String type, Object value) {
        return switch (type) {
            case "null" -> value == null;
            case "string" -> value instanceof String;
            case "boolean" -> value instanceof Boolean;
            case "integer" -> value instanceof JsonNumber number && number.value().stripTrailingZeros().scale() <= 0;
            case "number" -> value instanceof JsonNumber;
            case "array" -> value instanceof List;
            default -> value instanceof Map;
        };
    }

    private static boolean within(Map<String, Object> s, JsonNumber number, String bound, String exclusive, int sign) {
        boolean open = Boolean.TRUE.equals(s.get(exclusive)); // 3.0
        if (s.get(bound) instanceof JsonNumber limit) {
            int order = number.value().compareTo(limit.value()) * sign;
            if (open ? order <= 0 : order < 0) {
                return false;
            }
        }
        return !(s.get(exclusive) instanceof JsonNumber limit) || number.value().compareTo(limit.value()) * sign > 0;
    }

    private static boolean elements(Map<String, Object> s, List<Object> value, Map<String, Object> named, boolean v30) {
        assertTrue(!v30 || !"array".equals(s.get("type")) || s.containsKey("items"), () -> "3.0: " + s);
        List<Object> prefix = s.containsKey("prefixItems") ? asArray(s.get("prefixItems")) : List.of();
        for (int i = 0; i < value.size(); i++) {
            Object schema = i < prefix.size() ? prefix.get(i) : s.getOrDefault("items", true);
            if (!accepts(schema, value.get(i), named, v30)) {
                return false;
            }
        }
        return (!(s.get("minItems") instanceof JsonNumber min) || value.size() >= min.value().intValue())
                && (!(s.get("maxItems") instanceof JsonNumber max) || value.size() <= max.value().intValue());
    }

    private static boolean properties(Map<String, Object> s, Map<String, Object> value, Map<String, Object> named,
                                      boolean v30) {
        Map<String, Object> known = s.containsKey("properties") ? asObject(s.get("properties")) : Map.of();
        for (Map.Entry<String, Object> property : value.entrySet()) {
            Object schema = known.containsKey(property.getKey())
                    ? known.get(property.getKey()) : s.getOrDefault("additionalProperties", true);
            if (!accepts(schema, property.getValue(), named, v30)) {
                return false;
            }
        }
        return !s.containsKey("required") || value.keySet().containsAll(asArray(s.get("required")));
    }

    private static final String[] VALUES = {"null", "true", "0", "3", "2.5", "\"a\"", "\"abc\"", "[]", "[1]",
            "[\"a\", null]", "[1, \"a\"]", "[[1]]", "{}", "{\"a\": null}", "{\"a\": \"a\"}", "{\"a\": 1, \"b\": \"abc\"}",
            "{\"b\": [3]}", "{\"b\": {\"a\": 0}}", "{\"c\": true}"};

    private static String oneOf(Random random, String... values) {
        return values[random.nextInt(values.length)];
    }

    /** The components the schemas below refer to. */
    private static final Map<String, Object> NAMED = Map.of(
            "N", json("{\"type\": [\"integer\", \"null\"], \"exclusiveMinimum\": 0}"),
            "S", json("{\"type\": \"string\", \"maxLength\": 2}"),
            "O", json("{\"type\": \"object\", \"properties\": {\"a\": {\"$ref\": \"#/components/schemas/N\"}}}"));

    /** {@code oneOf}; two alternatives for {@code null} would reject it, which {@code nullable} cannot say. */
    private static String exactlyOne(String... schemas) {
        long nullable = Stream.of(schemas).filter(schema -> accepts(json(schema), null, NAMED, false)).count();
        return "{\"" + (nullable > 1 ? "anyOf" : "oneOf") + "\": [" + String.join(", ", schemas) + "]}";
    }

    /** A 3.1 schema in the forms the Rust side writes, and some it does not. */
    private static String schema(Random random, int depth, boolean tuples) {
        String nullable = random.nextInt(3) == 0 ? ", \"null\"" : "";
        return switch (random.nextInt(depth == 0 ? 7 : tuples ? 14 : 13)) {
            case 0 -> "{\"type\": [\"string\"" + nullable + "]"
                    + oneOf(random, "", ", \"maxLength\": 2", ", \"minLength\": 2", ", \"enum\": [\"a\", null]") + "}";
            case 1 -> "{\"type\": [\"" + oneOf(random, "integer", "number") + "\"" + nullable + "]"
                    + oneOf(random, "", ", \"minimum\": 1", ", \"maximum\": 2.5")
                    + oneOf(random, "", ", \"exclusiveMinimum\": 0", ", \"exclusiveMaximum\": 3") + "}";
            case 2 -> oneOf(random, "{}", "true", "{\"description\": \"any\"}", "{\"type\": \"null\"}", "false");
            case 3 -> "{\"$ref\": \"#/components/schemas/" + oneOf(random, "N", "S", "O") + "\"}";
            case 4 -> "{\"$ref\": \"#/components/schemas/" + oneOf(random, "N", "S", "O") + "\", \"description\": \"d\"}";
            case 5 -> oneOf(random, "{\"const\": \"a\"}", "{\"enum\": [\"a\", 3]}", "{\"type\": \"boolean\", \"const\": true}");
            case 6 -> "{\"type\": [\"string\", \"integer\"" + nullable + "]}";
            case 7 -> "{\"type\": [\"array\"" + nullable + "]" + (random.nextInt(4) == 0 ? ""
                    : ", \"items\": " + schema(random, depth - 1, tuples)) + oneOf(random, "", ", \"minItems\": 1") + "}";
            case 8, 9 -> "{\"type\": [\"object\"" + nullable + "], \"properties\": {\"a\": "
                    + schema(random, depth - 1, tuples) + ", \"b\": " + schema(random, depth - 1, tuples) + "}"
                    + oneOf(random, "", ", \"required\": [\"a\"]")
                    + oneOf(random, "", ", \"additionalProperties\": false",
                            ", \"additionalProperties\": " + schema(random, 0, false)) + "}";
            case 10 -> "{\"anyOf\": [" + schema(random, depth - 1, tuples) + ", {\"type\": \"null\"}]}";
            case 11 -> "{\"" + oneOf(random, "anyOf", "allOf") + "\": [" + schema(random, depth - 1, tuples) + ", "
                    + schema(random, depth - 1, tuples) + "]}";
            // A tuple becomes a wider schema, which turns `oneOf` and `not` around.
            case 12 -> oneOf(random, "{\"not\": " + schema(random, depth - 1, false) + "}",
                    exactlyOne(schema(random, depth - 1, false), schema(random, depth - 1, false)),
                    exactlyOne(schema(random, depth - 1, false), "{\"type\": \"string\", \"maxLength\": 1}",
                            "{\"type\": \"null\"}"));
            default -> "{\"type\": \"array\", \"prefixItems\": [" + (random.nextInt(4) == 0 ? ""
                    : schema(random, depth - 1, true) + ", " + schema(random, depth - 1, true))
                    + "]" + oneOf(random, "", ", \"minItems\": 2, \"maxItems\": 2", ", \"maxItems\": 0",
                            ", \"items\": false", ", \"items\": {\"type\": \"string\"}") + "}";
        };
    }

    @Test
    void aSchemaAcceptsTheValuesItAcceptedBefore() {
        Random random = new Random(20261224);
        Map<String, Object> after = asObject(OpenApiJson.deepCopy(NAMED));
        after.replaceAll((name, schema) -> OpenApi30.schema(schema));
        int accepted = 0;
        for (int round = 0; round < 20_000; round++) {
            boolean tuples = round % 4 == 0;
            String text = schema(random, 2, tuples);
            Object converted = OpenApi30.schema(json(text));
            // Said once is said: the merger converts springdoc's own (3.0) component to compare it.
            assertEquals(converted, OpenApi30.schema(OpenApiJson.deepCopy(converted)), text);
            for (String value : VALUES) {
                boolean was = accepts(json(text), json(value), NAMED, false);
                boolean is = accepts(converted, json(value), after, true);
                assertTrue(tuples ? is || !was : is == was,
                        () -> value + ": " + was + " by " + text + ", now " + is + " by " + OpenApiJson.write(converted));
                accepted += was ? 1 : 0;
            }
        }
        assertTrue(accepted > 50_000 && accepted < 330_000, "values on both sides: " + accepted);
    }

    /** Two Rust apps sharing a type: the second one's is the first one's, also through swagger's 3.0 model. */
    @Test
    void aTypeTwoAppsShareIsMergedOnce() {
        OpenAPI model = SwaggerJson31.read(true, "{\"openapi\": \"3.0.1\", \"paths\": {}}".getBytes(StandardCharsets.UTF_8), OpenAPI.class);
        new VesperaOpenApiMerger(app -> SPEC.replace("/rust/items", "/" + app).getBytes(StandardCharsets.UTF_8),
                List.of("_default", "admin"), ProxyPathPatterns.defaults(), "X-App", true).customise(model);
        assertEquals(List.of("/_default/{id}", "/admin/{id}"), new ArrayList<>(model.getPaths().keySet()));
        assertEquals(List.of("Item", "User"), new ArrayList<>(model.getComponents().getSchemas().keySet()));
    }
}
