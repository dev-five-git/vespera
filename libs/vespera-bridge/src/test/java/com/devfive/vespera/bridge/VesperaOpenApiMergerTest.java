package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.swagger.v3.oas.models.Components;
import io.swagger.v3.oas.models.OpenAPI;
import io.swagger.v3.oas.models.Operation;
import io.swagger.v3.oas.models.PathItem;
import io.swagger.v3.oas.models.Paths;
import io.swagger.v3.oas.models.media.Schema;
import io.swagger.v3.oas.models.media.StringSchema;
import io.swagger.v3.oas.models.parameters.Parameter;
import io.swagger.v3.oas.models.tags.Tag;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** {@code vespera.bridge.springdoc.mode=merge}: {@link VesperaOpenApiMerger}. */
class VesperaOpenApiMergerTest {

    private static final String DEFAULT_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Rust", "version": "1.0.0"},
              "security": [{"bearer": []}],
              "tags": [{"name": "users"}, {"name": "java"}],
              "paths": {
                "/users/{id}": {
                  "get": {
                    "tags": ["users"],
                    "operationId": "getUser",
                    "responses": {"200": {"description": "ok", "content": {"application/json":
                      {"schema": {"$ref": "#/components/schemas/User"}}}}}
                  }
                },
                "/public": {"get": {"security": [], "responses": {"200": {"description": "ok"}}}},
                "/java/hello": {"get": {"responses": {"200": {"description": "rust twin"}}}},
                "/internal/stats": {"get": {"responses": {"200": {"description": "ok"}}}}
              },
              "components": {
                "schemas": {
                  "User": {"type": "object", "properties": {"id": {"type": "integer"},
                    "role": {"$ref": "#/components/schemas/Role"}}},
                  "Role": {"type": "string"},
                  "Shared": {"type": "string"},
                  "Pet": {"oneOf": [{"$ref": "#/components/schemas/User"}],
                    "discriminator": {"propertyName": "kind",
                      "mapping": {"user": "#/components/schemas/User"}}}
                },
                "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}
              }
            }
            """;

    private static final String ADMIN_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Admin", "version": "1.0.0"},
              "paths": {
                "/stats": {"get": {"parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
                  "responses": {"200": {"description": "ok"}}}},
                "/public": {"get": {"responses": {"200": {"description": "admin twin"}}}}
              }
            }
            """;

    /** springdoc's document of the Java side: one path, a clashing {@code User} and an equal {@code Shared}. */
    private static OpenAPI springdocDocument() {
        Schema<Object> javaUser = new Schema<>();
        javaUser.setType("object");
        javaUser.setDescription("the Java user");
        return new OpenAPI()
                .paths(new Paths().addPathItem("/java/hello", new PathItem().get(new Operation().operationId("hello"))))
                .components(new Components()
                        .addSchemas("User", javaUser)
                        .addSchemas("Shared", new StringSchema()))
                .addTagsItem(new Tag().name("java").description("Java tag"));
    }

    private static VesperaOpenApiMerger merger(VesperaOpenApiSource source, List<String> apps) {
        return new VesperaOpenApiMerger(source, apps,
                new ProxyPathPatterns(List.of("/**"), List.of("/internal/**")), "X-App");
    }

    private static byte[] bytes(String json) {
        return json.getBytes(StandardCharsets.UTF_8);
    }

    /**
     * An operation is wherever a Path Item can be. The ids of the paths that are not merged do
     * not count, neither as clashing nor as taken, and a link follows its operation.
     */
    @Test
    void anOperationIdInUseIsRenamedWhereverTheOperationIs() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1"},
                 "paths": {
                   "/java/hello": {"get": {"operationId": "twin", "responses": {}}},
                   "/internal/x": {"get": {"operationId": "vespera_hello", "responses": {}}},
                   "/a": {"get": {"operationId": "hello", "responses": {"200": {"description": "ok",
                     "links": {"again": {"operationId": "hello"}, "other": {"operationId": "own"}}}}}},
                   "/b": {"get": {"operationId": "own", "responses": {},
                     "callbacks": {"done": {"{$url}": {"post": {"operationId": "ping", "responses": {}}}}}}}},
                 "webhooks": {"mine": {"post": {"operationId": "pinged", "responses": {}}},
                              "java": {"post": {"operationId": "dropped", "responses": {}}}},
                 "components": {"pathItems": {"Item": {"get": {"operationId": "shared", "responses": {}}}}}}
                """;
        OpenAPI doc = SwaggerJson31.read(bytes("""
                {"openapi": "3.1.0",
                 "paths": {"/java/hello": {"get": {"operationId": "hello", "responses": {},
                   "callbacks": {"c": {"{$url}": {"post": {"operationId": "pinged", "responses": {}}}}}}}},
                 "webhooks": {"java": {"post": {"operationId": "ping", "responses": {}}}},
                 "components": {
                   "pathItems": {"JavaItem": {"get": {"operationId": "shared", "responses": {}}}},
                   "callbacks": {"JavaCallback": {"{$url}": {"post": {"operationId": "own", "responses": {}}}}}}}
                """), OpenAPI.class);
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Operation a = doc.getPaths().get("/a").getGet();
        assertEquals("vespera_hello", a.getOperationId());
        assertEquals("vespera_hello", a.getResponses().get("200").getLinks().get("again").getOperationId());
        assertEquals("vespera_own", a.getResponses().get("200").getLinks().get("other").getOperationId());
        Operation b = doc.getPaths().get("/b").getGet();
        assertEquals("vespera_own", b.getOperationId());
        assertEquals("vespera_ping", b.getCallbacks().get("done").get("{$url}").getPost().getOperationId());
        assertEquals("vespera_pinged", doc.getWebhooks().get("mine").getPost().getOperationId());
        assertEquals("vespera_shared", doc.getComponents().getPathItems().get("Item").getGet().getOperationId());
        assertEquals("hello", doc.getPaths().get("/java/hello").getGet().getOperationId());
        assertEquals("ping", doc.getWebhooks().get("java").getPost().getOperationId());
    }

    @Test
    void mergesPathsComponentsAndTagsRenamingClashingComponents() {
        OpenAPI doc = springdocDocument();
        merger(app -> bytes(DEFAULT_SPEC), List.of("_default")).customise(doc);

        // Paths: excluded by the proxy patterns / already documented by springdoc are skipped.
        assertEquals(List.of("/java/hello", "/users/{id}", "/public"), List.copyOf(doc.getPaths().keySet()));
        assertEquals("hello", doc.getPaths().get("/java/hello").getGet().getOperationId());

        // Components: clashing `User` renamed (refs rewritten, incl. discriminator mapping), equal `Shared` shared.
        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertEquals("the Java user", schemas.get("User").getDescription());
        assertNotNull(schemas.get("vespera_User"));
        assertNotNull(schemas.get("Role"));
        assertNull(schemas.get("vespera_Shared"));
        assertEquals("#/components/schemas/Role",
                ((Schema<?>) schemas.get("vespera_User").getProperties().get("role")).get$ref());
        Schema<?> pet = schemas.get("Pet");
        assertEquals("#/components/schemas/vespera_User", pet.getOneOf().get(0).get$ref());
        assertEquals("#/components/schemas/vespera_User", pet.getDiscriminator().getMapping().get("user"));
        assertEquals("#/components/schemas/vespera_User", doc.getPaths().get("/users/{id}").getGet()
                .getResponses().get("200").getContent().get("application/json").getSchema().get$ref());
        assertNotNull(doc.getComponents().getSecuritySchemes().get("bearer"));

        // Document-level security copied onto operations without their own.
        assertEquals(List.of("bearer"), List.copyOf(doc.getPaths().get("/users/{id}").getGet()
                .getSecurity().get(0).keySet()));
        assertTrue(doc.getPaths().get("/public").getGet().getSecurity().isEmpty());

        // Tags: missing ones added, existing kept.
        assertEquals(List.of("java", "users"), doc.getTags().stream().map(Tag::getName).toList());
        assertEquals("Java tag", doc.getTags().get(0).getDescription());
    }

    @Test
    void renamedSecuritySchemesAreRenamedInSecurityRequirements() {
        String spec = DEFAULT_SPEC.replace("\"/internal/stats\": {\"get\": {",
                "\"/internal/stats\": {\"get\": {\"security\": [{\"bearer\": [\"read\"], \"apiKey\": []}], ");
        OpenAPI doc = springdocDocument();
        // springdoc already has a *different* `bearer` (a JWT one).
        doc.getComponents().addSecuritySchemes("bearer", new io.swagger.v3.oas.models.security.SecurityScheme()
                .type(io.swagger.v3.oas.models.security.SecurityScheme.Type.HTTP)
                .scheme("bearer").bearerFormat("JWT"));
        // Keep /internal/** so the operation-level requirement is merged too.
        new VesperaOpenApiMerger(app -> bytes(spec), List.of("_default"),
                ProxyPathPatterns.defaults(), "X-App").customise(doc);

        assertEquals("JWT", doc.getComponents().getSecuritySchemes().get("bearer").getBearerFormat());
        assertNotNull(doc.getComponents().getSecuritySchemes().get("vespera_bearer"));
        // Copied top-level requirement: references the renamed key.
        assertEquals(List.of("vespera_bearer"), List.copyOf(doc.getPaths().get("/users/{id}").getGet()
                .getSecurity().get(0).keySet()));
        // Operation-level requirement: renamed key, order and scopes kept, other keys untouched.
        Map<String, List<String>> requirement = doc.getPaths().get("/internal/stats").getGet().getSecurity().get(0);
        assertEquals(List.of("vespera_bearer", "apiKey"), List.copyOf(requirement.keySet()));
        assertEquals(List.of("read"), requirement.get("vespera_bearer"));
        assertTrue(doc.getPaths().get("/public").getGet().getSecurity().isEmpty());
        // springdoc's own operations are untouched.
        assertNull(doc.getPaths().get("/java/hello").getGet().getSecurity());
    }

    @Test
    void aTextuallyEqualComponentReferringToARenamedOneIsRenamedToo() {
        // Java: Item (a string) and Page -> Item. Rust: a different Item (an
        // object) and a Page whose JSON equals Java's Page before the rename.
        OpenAPI doc = new OpenAPI().components(new Components()
                .addSchemas("Item", new StringSchema())
                .addSchemas("Page", new Schema<>().$ref("#/components/schemas/Item")));
        String spec = """
                {
                  "openapi": "3.1.0",
                  "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/page": {"get": {"responses": {"200": {"description": "ok",
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Page"}}}}}}}},
                  "components": {"schemas": {
                    "Page": {"$ref": "#/components/schemas/Item"},
                    "Item": {"type": "object", "properties": {"id": {"type": "integer"}}}
                  }}
                }
                """;
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertEquals("#/components/schemas/Item", schemas.get("Page").get$ref(), "Java's Page untouched");
        assertNotNull(schemas.get("vespera_Item"));
        assertEquals("#/components/schemas/vespera_Item", schemas.get("vespera_Page").get$ref(),
                "Rust's Page keeps pointing at Rust's Item");
        assertEquals("#/components/schemas/vespera_Page", doc.getPaths().get("/page").getGet()
                .getResponses().get("200").getContent().get("application/json").getSchema().get$ref());
    }

    /**
     * Only {@code $ref} values and {@code discriminator.mapping} values are pointers;
     * a description, default or example that merely equals a renamed pointer is data.
     */
    @Test
    void aNonRefStringEqualToARenamedPointerIsLeftUnchanged() {
        OpenAPI doc = new OpenAPI().components(new Components()
                .addSchemas("Item", new StringSchema()));
        String spec = """
                {
                  "openapi": "3.1.0",
                  "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/note": {"get": {"responses": {"200": {"description": "ok",
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Note"}}}}}}}},
                  "components": {"schemas": {
                    "Item": {"type": "object", "properties": {"id": {"type": "integer"}}},
                    "Note": {"type": "object", "description": "#/components/schemas/Item",
                      "default": "#/components/schemas/Item",
                      "properties": {"item": {"$ref": "#/components/schemas/Item"}}}
                  }}
                }
                """;
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertNotNull(schemas.get("vespera_Item"), "the clashing Item is renamed");
        Schema<?> note = schemas.get("Note");
        assertEquals("#/components/schemas/Item", note.getDescription());
        assertEquals("#/components/schemas/Item", note.getDefault());
        assertEquals("#/components/schemas/vespera_Item",
                ((Schema<?>) note.getProperties().get("item")).get$ref(), "a $ref is rewritten");
    }

    /**
     * A data keyword is not descended into, even when its value is an object that
     * holds a {@code $ref}-shaped entry; a property <em>named</em> {@code example} is
     * a schema though, so its {@code $ref} is still rewritten.
     */
    @Test
    void dataKeywordsAreNotDescendedIntoButPropertiesNamedAsKeywordsAre() {
        OpenAPI doc = new OpenAPI().components(new Components()
                .addSchemas("Item", new StringSchema()));
        String spec = """
                {
                  "openapi": "3.1.0",
                  "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/note": {"get": {"responses": {"200": {"description": "ok",
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Note"}}}}}}}},
                  "components": {"schemas": {
                    "Item": {"type": "object", "properties": {"id": {"type": "integer"}}},
                    "Note": {"type": "object",
                      "example": {"$ref": "#/components/schemas/Item"},
                      "examples": [{"$ref": "#/components/schemas/Item"}],
                      "x-ext": {"$ref": "#/components/schemas/Item"},
                      "properties": {
                        "example": {"$ref": "#/components/schemas/Item"},
                        "default": {"type": "object", "properties": {"x": {"$ref": "#/components/schemas/Item"}}}
                      }}
                  }}
                }
                """;
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Schema<?> note = doc.getComponents().getSchemas().get("Note");
        assertEquals(Map.of("$ref", "#/components/schemas/Item"), note.getExample(),
                "an object-valued example is data and is left alone");
        assertEquals(List.of(Map.of("$ref", "#/components/schemas/Item")), note.getExamples(),
                "an examples list is data and is left alone");
        assertEquals("#/components/schemas/Item", ((Map<?, ?>) note.getExtensions().get("x-ext")).get("$ref"),
                "an extension is data and is left alone");
        assertEquals("#/components/schemas/vespera_Item",
                ((Schema<?>) note.getProperties().get("example")).get$ref(),
                "a property named example is a schema and its $ref is rewritten");
        Schema<?> defaultProperty = (Schema<?>) note.getProperties().get("default");
        assertEquals("#/components/schemas/vespera_Item",
                ((Schema<?>) defaultProperty.getProperties().get("x")).get$ref(),
                "a property named default is a schema and its nested $ref is rewritten");
    }

    @Test
    void publicRustOperationsDoNotInheritJavasTopLevelSecurity() {
        String spec = """
                {
                  "openapi": "3.1.0",
                  "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {
                    "/open": {"get": {"responses": {"200": {"description": "ok"}}}},
                    "/locked": {"get": {"security": [{"key": []}], "responses": {"200": {"description": "ok"}}}}
                  }
                }
                """;
        OpenAPI doc = springdocDocument().addSecurityItem(
                new io.swagger.v3.oas.models.security.SecurityRequirement().addList("javaJwt"));
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        assertTrue(doc.getPaths().get("/open").getGet().getSecurity().isEmpty(), "explicitly public");
        assertEquals(List.of("key"), List.copyOf(doc.getPaths().get("/locked").getGet()
                .getSecurity().get(0).keySet()));
        // Without a Java top-level requirement nothing is added.
        OpenAPI plain = springdocDocument();
        merger(app -> bytes(spec), List.of("_default")).customise(plain);
        assertNull(plain.getPaths().get("/open").getGet().getSecurity());
    }

    @Test
    void securitySchemeRenamesComeFromTheSchemeRefsOnly() {
        assertEquals(Map.of("a/b", "vespera_a/b"), VesperaOpenApiMerger.securitySchemeRenames(Map.of(
                "#/components/securitySchemes/a~1b", "#/components/securitySchemes/vespera_a~1b",
                "#/components/schemas/User", "#/components/schemas/vespera_User")));
    }

    @Test
    void namedAppsGetTheAppHeaderAndLoseClashingPaths() {
        OpenAPI doc = new OpenAPI();
        merger(app -> bytes("_default".equals(app) ? DEFAULT_SPEC : ADMIN_SPEC), List.of("_default", "admin"))
                .customise(doc);

        assertTrue(doc.getPaths().containsKey("/stats"));
        assertEquals("ok", doc.getPaths().get("/public").getGet().getResponses().get("200").getDescription());
        // No springdoc components to clash with: names kept as they are.
        assertNotNull(doc.getComponents().getSchemas().get("User"));

        List<Parameter> parameters = doc.getPaths().get("/stats").getGet().getParameters();
        assertEquals(List.of("q", "X-App"), parameters.stream().map(Parameter::getName).toList());
        Parameter header = parameters.get(1);
        assertEquals("header", header.getIn());
        assertTrue(header.getRequired());
        assertEquals(List.of("admin"), header.getSchema().getEnum());
        // The default app's operations carry no app header.
        assertNull(doc.getPaths().get("/users/{id}").getGet().getParameters());
    }

    @Test
    void anOperationThatAlreadyDeclaresTheAppHeaderKeepsItsOwnParameter() {
        String admin = """
                {"openapi": "3.1.0", "info": {"title": "Admin", "version": "1.0.0"},
                  "paths": {"/stats": {"get": {"parameters": [
                    {"name": "x-app", "in": "header", "description": "the caller's own",
                     "schema": {"type": "string"}}],
                    "responses": {"200": {"description": "ok"}}}}}}
                """;
        OpenAPI doc = new OpenAPI();
        merger(app -> bytes("_default".equals(app) ? DEFAULT_SPEC : admin),
                List.of("_default", "admin")).customise(doc);

        List<Parameter> parameters = doc.getPaths().get("/stats").getGet().getParameters();
        // Case-insensitively the same header: one parameter, the operation's own.
        assertEquals(1, parameters.size());
        assertEquals("the caller's own", parameters.get(0).getDescription());
    }

    @Test
    void repeatedClashesGetNumberedNames() throws Exception {
        OpenAPI doc = new OpenAPI().components(new Components()
                .addSchemas("Role", new Schema<>().description("java"))
                .addSchemas("vespera_Role", new Schema<>().description("java too")));
        merger(app -> null, List.of()).merge(doc, "_default", bytes(DEFAULT_SPEC));
        assertEquals("java", doc.getComponents().getSchemas().get("Role").getDescription());
        assertNotNull(doc.getComponents().getSchemas().get("vespera_Role_2"));
        assertEquals("#/components/schemas/vespera_Role_2",
                ((Schema<?>) doc.getComponents().getSchemas().get("User").getProperties().get("role")).get$ref());
    }

    @Test
    void unavailableOrBrokenDocumentsLeaveSpringdocsDocumentAlone() {
        OpenAPI doc = springdocDocument();
        merger(app -> switch (app) {
            case "_default" -> null;
            case "broken" -> bytes("[1, 2]");
            case "invalid" -> bytes("{not json");
            default -> throw new IllegalStateException("404");
        }, List.of("_default", "broken", "invalid", "missing")).customise(doc);

        assertEquals(List.of("/java/hello"), List.copyOf(doc.getPaths().keySet()));
        assertEquals(2, doc.getComponents().getSchemas().size());
        assertFalse(doc.getTags().isEmpty());

        OpenAPI empty = new OpenAPI();
        merger(app -> bytes("{\"openapi\":\"3.1.0\",\"info\":{\"title\":\"t\",\"version\":\"1\"}}"),
                List.of("_default")).customise(empty);
        assertNull(empty.getPaths());
        assertNull(empty.getComponents());
        assertNull(empty.getWebhooks());
    }

    /**
     * A linkage failure (an incompatible swagger-core / Jackson, as springdoc 3.2.1's
     * swagger-core 3 was for the Jackson-2-linked merger) skips that app's merge
     * instead of failing springdoc's whole document; a VM error (out of memory) still propagates.
     */
    @Test
    void linkageErrorsSkipTheMergeButVirtualMachineErrorsPropagate() {
        OpenAPI doc = springdocDocument();
        merger(app -> switch (app) {
            case "linkage" -> throw new NoSuchMethodError("Json31.mapper()");
            case "assertion" -> throw new AssertionError("boom");
            default -> bytes(DEFAULT_SPEC);
        }, List.of("linkage", "assertion", "_default")).customise(doc);
        // The apps after the failing ones are still merged.
        assertTrue(doc.getPaths().containsKey("/users/{id}"));

        OpenAPI other = springdocDocument();
        VesperaOpenApiMerger oom = merger(app -> {
            throw new OutOfMemoryError("test");
        }, List.of("_default"));
        org.junit.jupiter.api.Assertions.assertThrows(OutOfMemoryError.class, () -> oom.customise(other));
        // A StackOverflowError is skipped like a failure (VesperaSpringdocMergeRobustnessTest).
        assertFalse(VesperaOpenApiMerger.isFatal(new StackOverflowError()));
        assertFalse(VesperaOpenApiMerger.isFatal(new NoClassDefFoundError()));
    }

    /**
     * A document the merge leaves untouched (no rename, no operation change) reaches swagger as
     * fetched, a UTF-8 byte order mark included; a component identical to springdoc's is still
     * shared (springdoc's instance kept).
     */
    @Test
    void anUntouchedDocumentIsReadAsFetched() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/n": {"get": {"description": "caf\\u00e9 1e10", "responses": {"200":
                    {"description": "ok", "content": {"application/json":
                      {"schema": {"$ref": "#/components/schemas/Shared"}}}}}}}},
                  "components": {"schemas": {"Shared": {"type": "string"}, "Rust": {"type": "integer"}}}}
                """;
        byte[] withBom = new byte[bytes(spec).length + 3];
        withBom[0] = (byte) 0xEF;
        withBom[1] = (byte) 0xBB;
        withBom[2] = (byte) 0xBF;
        System.arraycopy(bytes(spec), 0, withBom, 3, withBom.length - 3);
        OpenAPI doc = springdocDocument();
        Schema<?> shared = doc.getComponents().getSchemas().get("Shared");
        doc.getTags().clear();
        merger(app -> withBom, List.of("_default")).customise(doc);

        assertEquals("café 1e10", doc.getPaths().get("/n").getGet().getDescription());
        org.junit.jupiter.api.Assertions.assertSame(shared, doc.getComponents().getSchemas().get("Shared"));
        assertNotNull(doc.getComponents().getSchemas().get("Rust"));
        assertNull(doc.getComponents().getSchemas().get("vespera_Shared"));
    }

    /** Tags are added once per name, after springdoc's, the first Rust spelling winning. */
    @Test
    void tagsAreAddedOncePerName() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "tags": [{"name": "java", "description": "rust java"}, {"name": "a", "description": "first"},
                    {"name": "a", "description": "second"}, {"description": "unnamed 1"},
                    {"description": "unnamed 2"}, {"name": "b"}]}
                """;
        OpenAPI doc = new OpenAPI().addTagsItem(new Tag().name("java").description("Java tag"));
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        assertEquals(java.util.Arrays.asList("java", "a", null, "b"),
                doc.getTags().stream().map(Tag::getName).toList());
        assertEquals("Java tag", doc.getTags().get(0).getDescription());
        assertEquals("first", doc.getTags().get(1).getDescription());
        assertEquals("unnamed 1", doc.getTags().get(2).getDescription());
    }

    /** A {@code $ref} into a renamed component (not only to it) follows the rename. */
    @Test
    void refsIntoARenamedComponentFollowTheRename() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/p": {"get": {"responses": {"200": {"description": "ok", "content":
                    {"application/json": {"schema": {"$ref": "#/components/schemas/Page/properties/items"}}}}}}}},
                  "components": {"schemas": {
                    "Page": {"type": "object", "properties": {"items": {"type": "array"}}},
                    "Other": {"$ref": "#/components/schemas/Page/properties/items"},
                    "My Dto": {"$ref": "#/components/schemas/My%20Dto/properties/self"}}}}
                """;
        Schema<Object> javaPage = new Schema<>();
        javaPage.setDescription("the Java page");
        Schema<Object> javaDto = new Schema<>();
        javaDto.setDescription("the Java dto");
        OpenAPI doc = new OpenAPI().components(new Components().addSchemas("Page", javaPage)
                .addSchemas("My Dto", javaDto));
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertEquals("the Java page", schemas.get("Page").getDescription());
        assertEquals("#/components/schemas/vespera_Page/properties/items", doc.getPaths().get("/p").getGet()
                .getResponses().get("200").getContent().get("application/json").getSchema().get$ref());
        assertEquals("#/components/schemas/vespera_Page/properties/items", schemas.get("Other").get$ref());
        assertEquals("#/components/schemas/vespera_My%20Dto/properties/self",
                schemas.get("vespera_My Dto").get$ref());
    }

    /** A document that is not valid UTF-8 is skipped, never merged with U+FFFD in place of its bytes. */
    @Test
    void malformedUtf8DocumentIsNotMerged() {
        byte[] spec = bytes("""
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/n": {"get": {"description": "X", "responses": {"200": {"description": "ok"}}}}}}
                """);
        for (int i = 0; i < spec.length; i++) {
            if (spec[i] == 'X') {
                spec[i] = (byte) 0xFF;
            }
        }
        OpenAPI doc = new OpenAPI();
        merger(app -> spec, List.of("_default")).customise(doc);
        assertNull(doc.getPaths());
    }

    /** A component that differs from springdoc's only in how a number is spelled is shared, not renamed. */
    @Test
    void componentsEqualUpToNumberSpellingAreShared() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/n": {"get": {"responses": {"200": {"description": "ok", "content":
                    {"application/json": {"schema": {"$ref": "#/components/schemas/Limit"}}}}}}}},
                  "components": {"schemas": {"Limit": {"maximum": 150.0, "minimum": 1e0}}}}
                """;
        OpenAPI doc = new OpenAPI().components(new Components().addSchemas("Limit", new Schema<>()
                .maximum(new java.math.BigDecimal("150")).minimum(java.math.BigDecimal.ONE)));
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        assertEquals(List.of("Limit"), List.copyOf(doc.getComponents().getSchemas().keySet()));
        assertEquals("#/components/schemas/Limit", doc.getPaths().get("/n").getGet().getResponses().get("200")
                .getContent().get("application/json").getSchema().get$ref());
    }

    /** Numbers, escapes and non-ASCII text survive the merger's own JSON tree into swagger's model. */
    @Test
    void scalarsRoundTripIntoTheSwaggerModel() {
        String spec = """
                {"openapi": "3.1.0", "info": {"title": "Rust", "version": "1.0.0"},
                  "paths": {"/n": {"get": {"description": "caf\\u00e9 \\"q\\" \\\\ \\n ☕",
                    "parameters": [{"name": "limit", "in": "query",
                      "schema": {"type": "integer", "minimum": 1, "maximum": 1.5E2, "default": 10}}],
                    "responses": {"200": {"description": "ok"}}}}}}
                """;
        OpenAPI doc = new OpenAPI();
        merger(app -> bytes(spec), List.of("_default")).customise(doc);

        Operation get = doc.getPaths().get("/n").getGet();
        assertEquals("café \"q\" \\ \n ☕", get.getDescription());
        Schema<?> limit = get.getParameters().get(0).getSchema();
        assertEquals(0, new java.math.BigDecimal("1").compareTo(limit.getMinimum()));
        assertEquals(0, new java.math.BigDecimal("150").compareTo(limit.getMaximum()));
        assertEquals("10", String.valueOf(limit.getDefault()));
    }

    private static final String WEBHOOK_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Rust", "version": "1.0.0"},
              "security": [{"bearer": []}],
              "webhooks": {
                "userCreated": {"post": {"responses": {"200": {"description": "ok"}},
                  "requestBody": {"content": {"application/json":
                    {"schema": {"$ref": "#/components/schemas/User"}}}}}},
                "petAdded": {"post": {"responses": {"200": {"description": "rust pet"}}}}
              },
              "components": {"schemas": {"User": {"type": "object"}}}
            }
            """;

    @Test
    void webhooksMergeByNameWithTheSameClashHandling() {
        OpenAPI doc = springdocDocument();
        // springdoc already documents `petAdded`; its definition is kept.
        doc.setWebhooks(new java.util.LinkedHashMap<>(Map.of("petAdded",
                new PathItem().post(new Operation().description("springdoc pet")))));

        merger(app -> bytes(WEBHOOK_SPEC), List.of("_default")).customise(doc);

        assertEquals("springdoc pet", doc.getWebhooks().get("petAdded").getPost().getDescription());
        PathItem created = doc.getWebhooks().get("userCreated");
        assertNotNull(created, "the Rust webhook is merged, not dropped with the patterns");
        // The Rust component it references was renamed (the springdoc `User` clashes): refs rewritten.
        assertEquals("#/components/schemas/vespera_User", ((Schema<?>) created.getPost().getRequestBody()
                .getContent().get("application/json").getSchema()).get$ref());
        assertNotNull(doc.getComponents().getSchemas().get("vespera_User"));
        // The document-level security is copied onto the webhook operation, as onto a path operation.
        assertEquals(List.of("bearer"), List.copyOf(created.getPost().getSecurity().get(0).keySet()));
        assertNull(created.getPost().getParameters(), "no app-selection header on a webhook");
    }

    @Test
    void aRustDocumentWithoutWebhooksLeavesTheHostsWebhooksAsTheyAre() {
        OpenAPI doc = springdocDocument();
        doc.setWebhooks(new java.util.LinkedHashMap<>(Map.of("petAdded",
                new PathItem().post(new Operation().description("springdoc pet")))));

        merger(app -> bytes(DEFAULT_SPEC), List.of("_default")).customise(doc);

        assertEquals(List.of("petAdded"), List.copyOf(doc.getWebhooks().keySet()));
    }

    /** Operation-level security of a webhook and of its callback: the scheme key is renamed too. */
    private static final String WEBHOOK_SECURITY_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Rust", "version": "1.0.0"},
              "webhooks": {
                "userCreated": {"post": {"security": [{"bearer": ["hook"]}],
                  "responses": {"200": {"description": "ok"}},
                  "callbacks": {"onDone": {"{$request.body#/url}": {"post": {
                    "security": [{"bearer": []}], "responses": {"200": {"description": "cb"}}}}}}}}
              },
              "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}}
            }
            """;

    @Test
    void webhookAndCallbackOperationSecurityFollowASchemeRename() {
        OpenAPI doc = springdocDocument();
        // springdoc already has a different `bearer`, so the Rust one is renamed.
        doc.getComponents().addSecuritySchemes("bearer", new io.swagger.v3.oas.models.security.SecurityScheme()
                .type(io.swagger.v3.oas.models.security.SecurityScheme.Type.HTTP)
                .scheme("bearer").bearerFormat("JWT"));

        merger(app -> bytes(WEBHOOK_SECURITY_SPEC), List.of("_default")).customise(doc);

        assertNotNull(doc.getComponents().getSecuritySchemes().get("vespera_bearer"));
        PathItem created = doc.getWebhooks().get("userCreated");
        assertEquals(List.of("vespera_bearer"), List.copyOf(created.getPost().getSecurity().get(0).keySet()));
        assertEquals(List.of("hook"), created.getPost().getSecurity().get(0).get("vespera_bearer"));
        Operation callback = created.getPost().getCallbacks().get("onDone").get("{$request.body#/url}").getPost();
        assertEquals(List.of("vespera_bearer"), List.copyOf(callback.getSecurity().get(0).keySet()));
    }

    /** Reusable path items and callbacks in {@code components} are merged, so their requirements follow the rename too. */
    private static final String COMPONENT_SECURITY_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Rust", "version": "1.0.0"},
              "paths": {},
              "components": {
                "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}},
                "pathItems": {"Shared": {"get": {"security": [{"bearer": ["read"]}],
                  "responses": {"200": {"description": "ok"}}}}},
                "callbacks": {"onEvent": {"{$request.body#/url}": {"post": {"security": [{"bearer": []}],
                  "responses": {"200": {"description": "cb"}}}}}}
              }
            }
            """;

    @Test
    void componentPathItemAndCallbackSecurityFollowASchemeRename() {
        OpenAPI doc = springdocDocument();
        doc.getComponents().addSecuritySchemes("bearer", new io.swagger.v3.oas.models.security.SecurityScheme()
                .type(io.swagger.v3.oas.models.security.SecurityScheme.Type.HTTP)
                .scheme("bearer").bearerFormat("JWT"));

        merger(app -> bytes(COMPONENT_SECURITY_SPEC), List.of("_default")).customise(doc);

        assertNotNull(doc.getComponents().getSecuritySchemes().get("vespera_bearer"));
        Operation shared = doc.getComponents().getPathItems().get("Shared").getGet();
        assertEquals(List.of("vespera_bearer"), List.copyOf(shared.getSecurity().get(0).keySet()));
        assertEquals(List.of("read"), shared.getSecurity().get(0).get("vespera_bearer"));
        Operation callback = doc.getComponents().getCallbacks().get("onEvent")
                .get("{$request.body#/url}").getPost();
        assertEquals(List.of("vespera_bearer"), List.copyOf(callback.getSecurity().get(0).keySet()));
    }

    /** A component whose name needs percent-encoding in a {@code $ref}, as Rust writes it. */
    private static final String ENCODED_NAME_SPEC = """
            {
              "openapi": "3.1.0",
              "info": {"title": "Rust", "version": "1.0.0"},
              "paths": {"/dto": {"get": {"responses": {"200": {"description": "ok", "content": {"application/json":
                {"schema": {"$ref": "#/components/schemas/My%20Dto"}}}}}}}},
              "components": {"schemas": {"My Dto": {"type": "object", "properties": {"self":
                {"$ref": "#/components/schemas/My%20Dto"}}}}}
            }
            """;

    @Test
    void percentEncodedRustRefsAreRenamedLikePlainOnes() {
        OpenAPI doc = springdocDocument();
        // springdoc's own `My Dto` is a different component: the Rust one is renamed.
        Schema<Object> javaDto = new Schema<>();
        javaDto.setDescription("the Java dto");
        doc.getComponents().addSchemas("My Dto", javaDto);

        merger(app -> bytes(ENCODED_NAME_SPEC), List.of("_default")).customise(doc);

        Map<String, Schema> schemas = doc.getComponents().getSchemas();
        assertEquals("the Java dto", schemas.get("My Dto").getDescription());
        assertNotNull(schemas.get("vespera_My Dto"));
        // Rewritten to the form Rust uses (escape_schema_name), so it resolves to the renamed component.
        assertEquals("#/components/schemas/vespera_My%20Dto", ((Schema<?>) schemas.get("vespera_My Dto")
                .getProperties().get("self")).get$ref());
        assertEquals("#/components/schemas/vespera_My%20Dto", doc.getPaths().get("/dto").getGet().getResponses()
                .get("200").getContent().get("application/json").getSchema().get$ref());
    }

    @Test
    void pointerCanonicalFormMatchesRustEncodingAndPlainNames() {
        String base = "#/components/schemas/";
        assertEquals(base + "My Dto", VesperaOpenApiMerger.canonicalPointer(base + "My%20Dto"));
        assertEquals(base + "My Dto", VesperaOpenApiMerger.canonicalPointer(base + "My Dto"));
        // A literal slash is "~1" in the pointer; an encoded "/" decodes to the same name.
        assertEquals(base + "Pet~1Dog", VesperaOpenApiMerger.canonicalPointer(base + "Pet~1Dog"));
        assertEquals(base + "Pet~1Dog", VesperaOpenApiMerger.canonicalPointer(base + "Pet%2FDog"));
        // A literal tilde and percent sign: escaped in the pointer, percent-encoded by Rust.
        assertEquals(base + "a~0b%25", VesperaOpenApiMerger.canonicalPointer(base + "a~0b%2525"));
        assertEquals(base + "~01", VesperaOpenApiMerger.canonicalPointer(base + "~01"));
        // Not a pointer with a name segment: unchanged.
        assertEquals("no-slash", VesperaOpenApiMerger.canonicalPointer("no-slash"));
        // Nothing to decode: the pointer is its own canonical form (the same instance, no copy).
        String plain = base + "Plain_Dto-1.v2";
        org.junit.jupiter.api.Assertions.assertSame(plain, VesperaOpenApiMerger.canonicalPointer(plain));
        // A pointer into a component: the component segment is canonical, the rest kept as written.
        assertEquals(base + "My Dto/properties/a%20b",
                VesperaOpenApiMerger.canonicalPointer(base + "My%20Dto/properties/a%20b"));
        assertEquals("#/components/schemas", VesperaOpenApiMerger.canonicalPointer("#/components/schemas"));
        assertEquals("#/paths/a%20b", VesperaOpenApiMerger.canonicalPointer("#/paths/a%20b"));
        assertEquals(base + "%G1", VesperaOpenApiMerger.canonicalPointer(base + "%G1"));
        assertEquals(base + "My%20Dto", VesperaOpenApiMerger.encodedPointer(base + "My Dto"));
        assertEquals(base + "Pet~1Dog%C3%A9~0", VesperaOpenApiMerger.encodedPointer(base + "Pet~1Dogé~0"));
        assertEquals("aé%", VesperaOpenApiMerger.percentDecode("a%C3%A9%"));
        assertEquals("%zz", VesperaOpenApiMerger.percentDecode("%zz"));
        assertEquals("😀", VesperaOpenApiMerger.percentDecode("😀"));
    }
}
