package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.swagger.v3.oas.models.Components;
import io.swagger.v3.oas.models.OpenAPI;
import io.swagger.v3.oas.models.Operation;
import io.swagger.v3.oas.models.PathItem;
import io.swagger.v3.oas.models.Paths;
import io.swagger.v3.oas.models.links.Link;
import io.swagger.v3.oas.models.media.Schema;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/**
 * {@link VesperaOpenApiMerger} on documents built to break it: nesting at and beyond
 * {@link OpenApiJson#MAX_DEPTH} on a small thread stack, numbers no {@code BigDecimal}
 * holds, and a Link Object whose constant looks like a Reference Object.
 */
class VesperaSpringdocMergeRobustnessTest {

    private static final String SIMPLE = """
            {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1"},
             "paths": {"/ok": {"get": {"responses": {"200": {"description": "ok"}}}}}}
            """;

    /** springdoc's document: one path and a {@code User} every Rust {@code User} below clashes with. */
    private static OpenAPI springdocDocument() {
        Schema<Object> javaUser = new Schema<>();
        javaUser.setType("object");
        javaUser.setDescription("the Java user");
        return new OpenAPI()
                .paths(new Paths().addPathItem("/java/hello", new PathItem().get(new Operation().operationId("hello"))))
                .components(new Components().addSchemas("User", javaUser));
    }

    private static VesperaOpenApiMerger merger(VesperaOpenApiSource source, List<String> apps) {
        return new VesperaOpenApiMerger(source, apps, ProxyPathPatterns.defaults(), "X-App");
    }

    private static byte[] bytes(String json) {
        return json.getBytes(StandardCharsets.UTF_8);
    }

    /** Runs {@code task} on a thread with a {@code kib} KiB stack; rethrows what it threw. */
    static void onStack(int kib, Runnable task) {
        Throwable[] thrown = new Throwable[1];
        Thread thread = new Thread(null, () -> {
            try {
                task.run();
            } catch (Throwable failure) {
                thrown[0] = failure;
            }
        }, "small-stack-" + kib + "k", kib * 1024L);
        thread.start();
        try {
            thread.join();
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            throw new AssertionError(interrupted);
        }
        if (thrown[0] != null) {
            throw new AssertionError("on a " + kib + " KiB stack: " + thrown[0], thrown[0]);
        }
    }

    /**
     * A document whose {@code Deep} schema nests inline object schemas until its innermost
     * one (a {@code $ref} to {@code User}) sits {@code depth} levels down, plus a
     * {@code User} that clashes with springdoc's: the merge has to compare, rename, rewrite
     * and write the tree back, i.e. run every recursive pass.
     */
    private static String nested(int depth) {
        // root(1) > components(2) > schemas(3) > Deep(4), then two levels per nested schema.
        int schemas = (depth - 4) / 2;
        return "{\"openapi\":\"3.1.0\",\"info\":{\"title\":\"Rust\",\"version\":\"1\"},"
                + "\"paths\":{\"/deep\":{\"get\":{\"responses\":{\"200\":{\"description\":\"ok\"}}}}},"
                + "\"components\":{\"schemas\":{\"User\":{\"type\":\"string\"},\"Deep\":"
                + "{\"type\":\"object\",\"properties\":{\"p\":".repeat(schemas)
                + "{\"$ref\":\"#/components/schemas/User\"}"
                + "}}".repeat(schemas)
                + "}}}";
    }

    @Test
    void aDocumentAtTheNestingBoundMergesOnASmallStack() {
        // Class loading and static initialisers first, on a normal stack.
        merger(app -> bytes(nested(20)), List.of("_default")).customise(springdocDocument());

        assertEquals(0, OpenApiJson.MAX_DEPTH % 2);
        String atBound = nested(OpenApiJson.MAX_DEPTH);
        OpenAPI doc = springdocDocument();
        onStack(512, () -> merger(app -> bytes(atBound), List.of("_default")).customise(doc));

        assertTrue(doc.getPaths().containsKey("/deep"), "merged");
        assertEquals("the Java user", doc.getComponents().getSchemas().get("User").getDescription());
        Schema<?> schema = doc.getComponents().getSchemas().get("Deep");
        int levels = 0;
        while (schema.getProperties() != null) {
            schema = (Schema<?>) schema.getProperties().get("p");
            levels++;
        }
        assertEquals((OpenApiJson.MAX_DEPTH - 4) / 2, levels);
        assertEquals("#/components/schemas/vespera_User", schema.get$ref(), "the innermost $ref was rewritten");
    }

    /** Every recursive pass of the bridge itself, at the bound, on half of the smallest common stack. */
    @Test
    void theTreePassesFitASmallStackAtTheNestingBound() {
        int depth = OpenApiJson.MAX_DEPTH;
        String arrays = "[".repeat(depth) + "]".repeat(depth);
        String objects = "{\"items\":".repeat(depth - 1) + "{\"$ref\":\"#/components/schemas/A\"}"
                + "}".repeat(depth - 1);
        Map<String, String> renames = Map.of("#/components/schemas/A", "#/components/schemas/vespera_A");
        onStack(256, () -> {
            for (String json : List.of(arrays, objects)) {
                Object tree = OpenApiJson.parse(json);
                Object copy = OpenApiJson.deepCopy(tree);
                assertEquals(tree, copy);
                assertEquals(tree.hashCode(), copy.hashCode());
                assertEquals(json, OpenApiJson.write(copy));
                assertEquals(json, new String(OpenApiJson.writeUtf8(copy), StandardCharsets.UTF_8));
                VesperaOpenApiMerger.rewriteRefs(copy, renames);
                assertTrue(VesperaOpenApiMerger.equalAfterRenames(tree, copy, renames));
                assertEquals(json.replace("/A\"", "/vespera_A\""), OpenApiJson.write(copy));
            }
        });
    }

    /**
     * Nesting beyond the bound is refused by the parser (a bounded, shallow failure), so it
     * can never reach the unbounded recursion of a later pass: on a small stack too, that
     * app's document is skipped, springdoc's own stays as it was and the next app is merged.
     */
    @Test
    void aDocumentBeyondTheNestingBoundIsSkippedOnASmallStack() {
        String oneTooDeep = nested(OpenApiJson.MAX_DEPTH + 2);
        assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(oneTooDeep));
        String bottomless = "{\"paths\":{\"/x\":" + "{\"a\":".repeat(200_000) + "1" + "}".repeat(200_001) + "}";
        String arrays = "{\"x-deep\":" + "[".repeat(200_000) + "]".repeat(200_000) + "}";
        OpenAPI doc = springdocDocument();
        onStack(256, () -> merger(app -> bytes(switch (app) {
            case "one" -> oneTooDeep;
            case "bottomless" -> bottomless;
            case "arrays" -> arrays;
            default -> SIMPLE;
        }), List.of("one", "bottomless", "arrays", "last")).customise(doc));

        assertEquals(List.of("/java/hello", "/ok"), List.copyOf(doc.getPaths().keySet()));
        assertEquals(List.of("User"), List.copyOf(doc.getComponents().getSchemas().keySet()));
        // Only the app after the three skipped ones contributed (its header parameter says which).
        assertEquals("last", doc.getPaths().get("/ok").getGet().getParameters().get(0).getSchema()
                .getEnum().get(0));
    }

    /**
     * A stack overflow inside one app's merge (a small stack, swagger's mapper) skips that
     * app like any other failure: the merge changes springdoc's document only after its
     * last recursive pass. Other VM errors still propagate.
     */
    @Test
    void aStackOverflowSkipsThatAppOnly() {
        OpenAPI doc = springdocDocument();
        merger(app -> {
            if (app.equals("overflowing")) {
                throw new StackOverflowError("test");
            }
            return bytes(SIMPLE);
        }, List.of("overflowing", "_default")).customise(doc);
        assertEquals(List.of("/java/hello", "/ok"), List.copyOf(doc.getPaths().keySet()));
        assertFalse(VesperaOpenApiMerger.isFatal(new StackOverflowError()));
        assertTrue(VesperaOpenApiMerger.isFatal(new OutOfMemoryError()));
        assertTrue(VesperaOpenApiMerger.isFatal(new InternalError()));
    }

    /** {@code count} types, each referring to the next one; {@code format} is that of the last. */
    private static byte[] chain(int count, String format) {
        StringBuilder json = new StringBuilder("{\"openapi\": \"3.1.0\", \"components\": {\"schemas\": {");
        for (int i = 0; i < count; i++) {
            json.append("\"S").append(i).append("\": {\"properties\": {\"next\": {\"$ref\": \"#/components/schemas/S")
                    .append(i + 1).append("\"}}},");
        }
        return bytes(json.append("\"S").append(count).append("\": {\"format\": \"").append(format)
                .append("\"}}}}").toString());
    }

    /**
     * Only the last type differs, so each of the others is renamed because the one after it was:
     * comparing them all again after every rename took a minute for these.
     */
    @Test
    void aRenameIsCarriedThroughALongChainOfTypes() {
        OpenAPI doc = SwaggerJson31.read(chain(4000, "java"), OpenAPI.class);
        assertTimeoutPreemptively(Duration.ofSeconds(20),
                () -> merger(app -> chain(4000, "rust"), List.of("_default")).customise(doc));
        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertEquals(2 * 4001, schemas.size());
        assertEquals("#/components/schemas/vespera_S1",
                ((Schema<?>) schemas.get("vespera_S0").getProperties().get("next")).get$ref());
        assertEquals("rust", schemas.get("vespera_S4000").getFormat());
    }

    /**
     * A number beyond {@code BigDecimal} ({@code 1e2147483648}) used to fail the parse, and
     * with it that app's whole merge. It is kept as text: compared textually against
     * springdoc's component, and written back as it was.
     */
    @Test
    void aNumberBeyondBigDecimalDoesNotFailTheMerge() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1"},
                 "paths": {"/n": {"get": {"x-weight": 1e2147483648, "responses": {"200": {"description": "ok",
                   "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}}}}}}},
                 "components": {"schemas": {"User": {"type": "string", "x-limit": -12E-99999999999}}}}
                """;
        OpenAPI doc = springdocDocument();
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        assertTrue(doc.getPaths().containsKey("/n"), "merged");
        // The clashing User was renamed and the document written back, numbers as read.
        assertNotNull(doc.getComponents().getSchemas().get("vespera_User"));
        assertEquals("#/components/schemas/vespera_User", doc.getPaths().get("/n").getGet().getResponses()
                .get("200").getContent().get("application/json").getSchema().get$ref());
    }

    /**
     * OpenAPI 3.1 Link Object: {@code requestBody} is a constant or a runtime expression.
     * A constant object with a {@code $ref} member is data, so the rename of the component
     * it happens to name must not touch it; the link's own {@code $ref} (a Reference
     * Object) and the response schema are rewritten.
     */
    @Test
    void aConstantInALinkObjectIsNotRewritten() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1"},
                 "paths": {"/users": {"post": {"responses": {"201": {"description": "made",
                   "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}},
                   "links": {
                     "update": {"operationId": "updateUser", "parameters": {"id": "$response.body#/id"},
                       "requestBody": {"$ref": "#/components/schemas/User", "note": "a constant"}},
                     "shared": {"$ref": "#/components/links/ById"}}}}}}},
                 "components": {
                   "schemas": {"User": {"type": "string"}},
                   "links": {"ById": {"operationId": "getUser",
                     "requestBody": [{"$ref": "#/components/schemas/User"}]}}}}
                """;
        OpenAPI doc = springdocDocument();
        // springdoc already documents a different link `ById`, so the Rust one is renamed too.
        doc.getComponents().addLinks("ById", new Link().operationId("javaGetUser"));
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        var created = doc.getPaths().get("/users").getPost().getResponses().get("201");
        assertEquals("#/components/schemas/vespera_User",
                created.getContent().get("application/json").getSchema().get$ref());
        assertEquals("#/components/links/vespera_ById", created.getLinks().get("shared").get$ref());
        Link update = created.getLinks().get("update");
        assertEquals("$response.body#/id", update.getParameters().get("id"));
        assertEquals("{\"$ref\":\"#/components/schemas/User\",\"note\":\"a constant\"}",
                SwaggerJson31.write(update.getRequestBody()));
        assertEquals("[{\"$ref\":\"#/components/schemas/User\"}]",
                SwaggerJson31.write(doc.getComponents().getLinks().get("vespera_ById").getRequestBody()));
        assertNull(doc.getComponents().getLinks().get("vespera_ById").get$ref());
    }
}
