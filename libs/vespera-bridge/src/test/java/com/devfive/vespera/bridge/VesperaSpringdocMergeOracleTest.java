package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.OpenApiJson.asArray;
import static com.devfive.vespera.bridge.OpenApiJson.asObject;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.swagger.v3.oas.models.OpenAPI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.Set;
import org.junit.jupiter.api.Test;

/**
 * {@link VesperaOpenApiMerger} against an independent reference: random springdoc documents get two
 * random Rust documents merged in that fight over every kind of component name, and each operation
 * must still {@linkplain Meaning mean} what it meant in the document it comes from. The reference
 * knows the OpenAPI objects field by field ({@link #GRAMMAR}); the merger walks keywords.
 */
class VesperaSpringdocMergeOracleTest {

    /** Kind of object -> its field -> {@code <kind>}, {@code [<kind>]} (a list) or {@code {<kind>}} (a map). */
    private static final Map<String, Map<String, String>> GRAMMAR = Map.of(
            "pathItem", Map.of("get", "operation", "put", "operation", "post", "operation",
                    "parameters", "[parameter]"),
            "operation", Map.of("parameters", "[parameter]", "requestBody", "requestBody",
                    "responses", "{response}", "callbacks", "{callback}"),
            "response", Map.of("content", "{mediaType}", "headers", "{header}", "links", "{link}"),
            "requestBody", Map.of("content", "{mediaType}"),
            "parameter", Map.of("schema", "schema", "examples", "{example}"),
            "header", Map.of("schema", "schema"),
            "mediaType", Map.of("schema", "schema", "examples", "{example}"),
            "schema", Map.of("properties", "{schema}", "items", "schema", "additionalProperties", "schema",
                    "allOf", "[schema]", "anyOf", "[schema]", "oneOf", "[schema]", "not", "schema"));

    private static final Map<String, String> SECTIONS = Map.of("schema", "schemas", "response", "responses",
            "parameter", "parameters", "example", "examples", "requestBody", "requestBodies", "header", "headers",
            "link", "links", "callback", "callbacks", "pathItem", "pathItems");

    private static final List<String> METHODS = List.of("get", "put", "post");

    private static Object component(Map<String, Object> doc, String section, String name) {
        Map<String, Object> components = asObject(doc.get("components"));
        Map<String, Object> entries = components == null ? null : asObject(components.get(section));
        return entries == null ? null : entries.get(name);
    }

    /** An object of {@code doc} with every name replaced by what it stands for in {@code doc}. */
    private record Meaning(Map<String, Object> doc) {

        /** {@code depth} references deep: a recursive schema has no end. */
        Object of(String kind, Object node, int depth) {
            Map<String, Object> object = asObject(node);
            if (object == null) {
                return node;
            }
            Map<String, Object> out = new LinkedHashMap<>();
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String field = entry.getKey();
                Object value = entry.getValue();
                String type = "callback".equals(kind) ? "pathItem" : GRAMMAR.getOrDefault(kind, Map.of()).get(field);
                if ("$ref".equals(field) && SECTIONS.containsKey(kind)) {
                    value = target(kind, (String) value, depth);
                } else if ("schema".equals(kind) && "discriminator".equals(field)) {
                    Map<String, Object> discriminator = new LinkedHashMap<>(asObject(value));
                    Map<String, Object> mapping = asObject(discriminator.get("mapping"));
                    if (mapping != null) {
                        Map<String, Object> targets = new LinkedHashMap<>();
                        mapping.forEach((name, ref) -> targets.put(name, target("schema", (String) ref, depth)));
                        discriminator.put("mapping", targets);
                    }
                    value = discriminator;
                } else if ("operation".equals(kind) && "security".equals(field)) {
                    value = security(value);
                } else if ("operationId".equals(field) && ("operation".equals(kind) || "link".equals(kind))) {
                    value = "operation".equals(kind) ? "an id" : operation((String) value);
                } else if (type != null && type.startsWith("[")) {
                    List<Object> list = new ArrayList<>();
                    for (Object element : asArray(value)) {
                        list.add(of(type.substring(1, type.length() - 1), element, depth));
                    }
                    value = list;
                } else if (type != null && type.startsWith("{")) {
                    Map<String, Object> map = new LinkedHashMap<>();
                    asObject(value).forEach((name, element) ->
                            map.put(name, of(type.substring(1, type.length() - 1), element, depth)));
                    value = map;
                } else if (type != null) {
                    value = of(type, value, depth);
                }
                out.put(field, value);
            }
            return out;
        }

        private Object target(String kind, String ref, int depth) {
            String prefix = "#/components/" + SECTIONS.get(kind) + "/";
            assertTrue(ref.startsWith(prefix), ref);
            String name = VesperaOpenApiMerger.percentDecode(ref.substring(prefix.length()))
                    .replace("~1", "/").replace("~0", "~");
            Object found = component(doc, SECTIONS.get(kind), name);
            assertNotNull(found, () -> ref + " leads nowhere");
            return depth == 0 ? "..." : of(kind, found, depth - 1);
        }

        private Object security(Object requirements) {
            List<Object> out = new ArrayList<>();
            for (Object requirement : asArray(requirements)) {
                Set<Object> schemes = new HashSet<>();
                asObject(requirement).forEach((name, scopes) -> {
                    Object scheme = component(doc, "securitySchemes", name);
                    assertNotNull(scheme, () -> "no security scheme " + name);
                    schemes.add(List.of(scheme, scopes));
                });
                out.add(schemes);
            }
            return out;
        }

        /** Where the operation {@code id} of the document is. */
        private Object operation(String id) {
            for (Map.Entry<String, Object> path : asObject(doc.get("paths")).entrySet()) {
                for (String method : METHODS) {
                    Map<String, Object> operation = asObject(asObject(path.getValue()).get(method));
                    if (operation != null && id.equals(operation.get("operationId"))) {
                        return method + " " + path.getKey();
                    }
                }
            }
            return "nowhere";
        }
    }

    // ------------------------------------------------------------------ documents

    /** Names two documents both like, one of them what a renamed component would be called. */
    private static final String[] NAMES = {"A", "B", "C", "vespera_A", "My Dto", "x~y/z"};
    private static final String[] IDS = {"list", "get", "create", "vespera_list", "admin_list", "health", "update"};

    /** A random document whose references all lead somewhere. */
    private static final class Documents {
        private final Random random;
        private final Map<String, List<String>> names = new HashMap<>();
        private final List<String> ids = new ArrayList<>();
        private int serial;

        Documents(Random random) {
            this.random = random;
        }

        private boolean chance(int percent) {
            return random.nextInt(100) < percent;
        }

        private <T> T any(List<T> values) {
            return values.get(random.nextInt(values.size()));
        }

        private static Map<String, Object> object(Object... entries) {
            Map<String, Object> object = new LinkedHashMap<>();
            for (int i = 0; i < entries.length; i += 2) {
                object.put((String) entries[i], entries[i + 1]);
            }
            return object;
        }

        /** No link leads to an operation of {@code paths[0]}, which another document may have, too. */
        Map<String, Object> document(String... paths) {
            names.clear();
            ids.clear();
            Map<String, Object> components = object();
            for (String section : new String[] {"schemas", "responses", "parameters", "examples", "requestBodies",
                    "headers", "links", "callbacks", "securitySchemes"}) {
                List<String> chosen = new ArrayList<>();
                for (String name : NAMES) {
                    if (chance(section.equals("schemas") ? 70 : 35)) {
                        chosen.add(name);
                    }
                }
                names.put(section, chosen);
            }
            List<String> free = new ArrayList<>(List.of(IDS));
            Map<String, Object> items = object();
            List<String[]> slots = new ArrayList<>();
            for (String path : paths) {
                for (String method : METHODS) {
                    if (!free.isEmpty() && chance(60)) {
                        slots.add(new String[] {path, method, free.remove(random.nextInt(free.size()))});
                    }
                }
            }
            for (String[] slot : slots) {
                if (!slot[0].equals(paths[0])) {
                    ids.add(slot[2]);
                }
            }
            for (String[] slot : slots) {
                Map<String, Object> operation = operation(true);
                operation.put("operationId", slot[2]);
                asObject(items.computeIfAbsent(slot[0], path -> object())).put(slot[1], operation);
            }
            names.forEach((section, chosen) -> {
                Map<String, Object> entries = object();
                chosen.forEach(name -> entries.put(name, component(section)));
                if (!entries.isEmpty()) {
                    components.put(section, entries);
                }
            });
            Map<String, Object> doc = object("openapi", "3.1.0", "info", object("title", "t", "version", "1"));
            if (!names.get("securitySchemes").isEmpty() && chance(40)) {
                doc.put("security", security());
            }
            doc.put("paths", items);
            doc.put("components", components);
            return doc;
        }

        private Object component(String section) {
            return switch (section) {
                case "schemas" -> schema(3);
                case "responses" -> response(false);
                case "parameters" -> parameter(false);
                case "examples" -> object("value", data());
                case "requestBodies" -> body(false);
                case "headers" -> object("description", any(List.of("h1", "h2")), "schema", schema(1));
                case "links" -> link(false);
                case "callbacks" -> object("{$request.body#/url}", object("post", operation(false)));
                default -> any(List.of(object("type", "http", "scheme", "bearer"),
                        object("type", "http", "scheme", "basic"),
                        object("type", "apiKey", "name", "X-Key", "in", "header")));
            };
        }

        /** Data that looks like a pointer is still data. */
        private Object data() {
            return any(List.of("#/components/schemas/A", object("$ref", "#/components/schemas/A"),
                    List.of(object("$ref", "#/components/responses/B")), Boolean.TRUE, "text"));
        }

        private Map<String, Object> ref(String section) {
            String name = any(names.get(section));
            // As the Rust side writes it, or as a hand-written document may.
            String pointer = "#/components/" + section + "/" + name.replace("~", "~0").replace("/", "~1");
            return object("$ref", chance(70) ? VesperaOpenApiMerger.encodedPointer(pointer) : pointer);
        }

        private boolean refers(String section, boolean allowed) {
            return allowed && !names.get(section).isEmpty() && chance(50);
        }

        private Object schema(int depth) {
            if (refers("schemas", true)) {
                return ref("schemas");
            }
            return switch (depth == 0 ? random.nextInt(3) : random.nextInt(8)) {
                case 0 -> object("type", "string");
                case 1 -> object("type", "integer", "format", "int32");
                case 2 -> object("type", "string", "default", "#/components/schemas/A",
                        "examples", List.of("#/components/schemas/B"));
                case 3 -> object("type", "object", "properties",
                        object("$ref", schema(depth - 1), "links", schema(depth - 1), "default", schema(depth - 1)));
                case 4 -> object("type", "array", "items", schema(depth - 1));
                case 5 -> object(any(List.of("allOf", "anyOf", "oneOf")),
                        List.of(schema(depth - 1), schema(depth - 1)));
                case 6 -> object("type", "object", "additionalProperties", schema(depth - 1));
                default -> names.get("schemas").isEmpty() ? object("type", "boolean")
                        : object("oneOf", List.of(ref("schemas")), "discriminator", object("propertyName", "kind",
                                "mapping", object("k", ref("schemas").get("$ref"))));
            };
        }

        private Map<String, Object> media() {
            Map<String, Object> media = object("schema", schema(2));
            if (chance(30)) {
                media.put("examples", object("e", refers("examples", true) ? ref("examples") : object("value", data())));
            }
            return object("application/json", media);
        }

        private Object response(boolean refs) {
            if (refers("responses", refs)) {
                return ref("responses");
            }
            Map<String, Object> response = object("description", any(List.of("ok", "fine")));
            if (chance(60)) {
                response.put("content", media());
            }
            if (chance(30)) {
                response.put("headers", object("X-H", refers("headers", true)
                        ? ref("headers") : object("schema", schema(1))));
            }
            if (chance(30)) {
                response.put("links", object("next", link(true)));
            }
            return response;
        }

        private Object link(boolean refs) {
            if (refers("links", refs)) {
                return ref("links");
            }
            Map<String, Object> link = object("description", any(List.of("l1", "l2")));
            if (!ids.isEmpty()) {
                link.put("operationId", any(ids));
            }
            link.put("parameters", object("id", "$response.body#/id"));
            return link;
        }

        private Object parameter(boolean refs) {
            return refers("parameters", refs) ? ref("parameters")
                    : object("name", "q" + serial++, "in", "query", "schema", schema(1));
        }

        private Object body(boolean refs) {
            return refers("requestBodies", refs) ? ref("requestBodies") : object("content", media());
        }

        private Object security() {
            List<Object> requirements = new ArrayList<>();
            for (int i = random.nextInt(3); i > 0; i--) {
                Map<String, Object> requirement = object();
                for (int n = 1 + random.nextInt(2); n > 0; n--) {
                    requirement.put(any(names.get("securitySchemes")), List.of());
                }
                requirements.add(requirement);
            }
            return requirements;
        }

        private Map<String, Object> operation(boolean callbacks) {
            Map<String, Object> operation = object();
            if (chance(40)) {
                operation.put("parameters", List.of(parameter(true)));
            }
            if (chance(40)) {
                operation.put("requestBody", body(true));
            }
            operation.put("responses", object("200", response(true)));
            if (callbacks && chance(20)) {
                operation.put("callbacks", object("event", refers("callbacks", true) ? ref("callbacks")
                        : object("{$request.body#/other}", object("post", operation(false)))));
            }
            if (!names.get("securitySchemes").isEmpty() && chance(40)) {
                operation.put("security", security());
            }
            return operation;
        }
    }

    // ------------------------------------------------------------------ the check

    /** The document as swagger's model holds it: what it does not keep cannot be the merger's fault. */
    private static Map<String, Object> asModelled(Object doc) {
        return modelled(SwaggerJson31.read(OpenApiJson.writeUtf8(doc), OpenAPI.class));
    }

    private static Map<String, Object> modelled(OpenAPI model) {
        return asObject(OpenApiJson.parse(SwaggerJson31.write(model)));
    }

    /** The {@code operationId}s of {@code doc}, wherever an operation can be; each once. */
    private static void operationIds(Object node, List<String> out) {
        if (asArray(node) != null) {
            asArray(node).forEach(element -> operationIds(element, out));
        } else if (asObject(node) != null) {
            asObject(node).forEach((key, value) -> {
                if (METHODS.contains(key) && asObject(value) != null && asObject(value).containsKey("responses")
                        && asObject(value).get("operationId") instanceof String id) {
                    out.add(id);
                }
                operationIds(value, out);
            });
        }
    }

    private static Map<String, Object> operation(Map<String, Object> doc, String path, String method) {
        Map<String, Object> item = asObject(asObject(doc.get("paths")).get(path));
        return item == null ? null : asObject(item.get(method));
    }

    @Test
    void everyOperationStillMeansWhatItMeantInItsOwnDocument() {
        Random random = new Random(20261224);
        Documents documents = new Documents(random);
        int renamedIds = 0;
        for (int round = 0; round < 400; round++) {
            Map<String, Object> host = asModelled(documents.document("/java", "/both"));
            Map<String, Map<String, Object>> rust = new LinkedHashMap<>();
            rust.put("_default", documents.document("/both", "/rust", "/rust/{id}"));
            rust.put("admin", documents.document("/rust", "/admin"));

            OpenAPI model = SwaggerJson31.read(OpenApiJson.writeUtf8(host), OpenAPI.class);
            new VesperaOpenApiMerger(app -> OpenApiJson.writeUtf8(rust.get(app)), List.copyOf(rust.keySet()),
                    ProxyPathPatterns.defaults(), "X-App").customise(model);
            Map<String, Object> merged = modelled(model);
            String shown = "round " + round;

            // springdoc's own document: every component and every operation as it was.
            asObject(host.getOrDefault("components", Map.of())).forEach((section, entries) ->
                    asObject(entries).forEach((name, value) ->
                            assertEquals(value, component(merged, section, name), shown + " " + section + " " + name)));
            Set<String> documented = new HashSet<>();
            asObject(host.get("paths")).forEach((path, item) -> {
                documented.add(path);
                assertEquals(new Meaning(host).of("pathItem", item, 4),
                        new Meaning(merged).of("pathItem", asObject(merged.get("paths")).get(path), 4), shown);
            });
            boolean secured = !asArray(host.getOrDefault("security", List.of())).isEmpty();

            for (Map.Entry<String, Map<String, Object>> app : rust.entrySet()) {
                Map<String, Object> own = asModelled(app.getValue());
                Object required = own.get("security");
                for (String path : asObject(own.get("paths")).keySet()) {
                    if (!documented.add(path)) {
                        continue;
                    }
                    for (String method : METHODS) {
                        Map<String, Object> before = operation(own, path, method);
                        Map<String, Object> after = operation(merged, path, method);
                        assertEquals(before == null, after == null, shown);
                        if (before == null) {
                            continue;
                        }
                        // What the merge says it adds: the document's security, the app's header.
                        Map<String, Object> expected = new LinkedHashMap<>(before);
                        if (required != null && !asArray(required).isEmpty()) {
                            expected.putIfAbsent("security", required);
                        } else if (secured) {
                            expected.putIfAbsent("security", List.of());
                        }
                        Map<String, Object> actual = new LinkedHashMap<>(after);
                        if (app.getKey().equals("admin")) {
                            List<Object> parameters = new ArrayList<>(asArray(actual.remove("parameters")));
                            assertEquals("X-App", asObject(parameters.remove(parameters.size() - 1)).get("name"));
                            if (!parameters.isEmpty()) {
                                actual.put("parameters", parameters);
                            }
                        }
                        assertEquals(new Meaning(own).of("operation", expected, 4),
                                new Meaning(merged).of("operation", actual, 4),
                                () -> shown + " " + app.getKey() + " " + method + " " + path);
                        renamedIds += before.get("operationId").equals(after.get("operationId")) ? 0 : 1;
                    }
                }
            }
            List<String> ids = new ArrayList<>();
            operationIds(merged, ids);
            assertEquals(ids.size(), Set.copyOf(ids).size(), () -> shown + ": each id once, OpenAPI says: " + ids);
        }
        assertTrue(renamedIds > 100, "the documents fight over operation ids: " + renamedIds);
    }
}
