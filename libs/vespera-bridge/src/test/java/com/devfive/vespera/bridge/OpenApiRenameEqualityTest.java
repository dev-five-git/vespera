package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Random;
import org.junit.jupiter.api.Test;

/**
 * {@link VesperaOpenApiMerger#equalAfterRenames} answers exactly what rewriting a copy
 * ({@link VesperaOpenApiMerger#rewriteRefs}) and comparing it would, without touching the tree.
 */
class OpenApiRenameEqualityTest {

    private static final List<String> KEYS = List.of("$ref", "discriminator", "mapping", "properties",
            "example", "examples", "enum", "default", "const", "value", "x-ext", "items", "type", "allOf",
            "schemas", "content", "a");
    private static final List<String> POINTERS = List.of("#/components/schemas/A", "#/components/schemas/B",
            "#/components/schemas/A/properties/x", "#/components/schemas/My%20Dto", "#/components/schemas/C",
            "#/paths/~1a", "A", "#/components/responses/A");
    private static final Map<String, String> RENAMES = Map.of(
            "#/components/schemas/A", "#/components/schemas/vespera_A",
            "#/components/schemas/My Dto", "#/components/schemas/vespera_My Dto",
            "#/components/responses/A", "#/components/responses/vespera_A");

    @Test
    void matchesRewriteThenEqualsOnARandomCorpus() {
        Random random = new Random(42);
        int equal = 0;
        for (int i = 0; i < 20_000; i++) {
            Object node = tree(random, 0);
            String before = OpenApiJson.write(node);
            Object rewritten = OpenApiJson.deepCopy(node);
            VesperaOpenApiMerger.rewriteRefs(rewritten, RENAMES);
            // The other side: the rewritten tree, the raw tree, or the rewritten tree with one change.
            Object other = switch (random.nextInt(3)) {
                case 0 -> OpenApiJson.deepCopy(rewritten);
                case 1 -> OpenApiJson.deepCopy(node);
                default -> mutate(OpenApiJson.deepCopy(rewritten), random);
            };
            boolean expected = Objects.equals(rewritten, other);
            equal += expected ? 1 : 0;
            assertEquals(expected, VesperaOpenApiMerger.equalAfterRenames(node, other, RENAMES, false), before);
            assertEquals(before, OpenApiJson.write(node), "the tree must not change");
        }
        // The corpus exercises both outcomes.
        assertTrue(equal > 2_000 && equal < 18_000, "equal=" + equal);
    }

    @Test
    void handPickedCases() {
        Object rust = OpenApiJson.parse("""
                {"properties": {"example": {"$ref": "#/components/schemas/A"}},
                 "discriminator": {"propertyName": "k", "mapping": {"a": "#/components/schemas/A"}},
                 "example": {"$ref": "#/components/schemas/A"}}
                """);
        Object renamed = OpenApiJson.parse("""
                {"properties": {"example": {"$ref": "#/components/schemas/vespera_A"}},
                 "discriminator": {"propertyName": "k", "mapping": {"a": "#/components/schemas/vespera_A"}},
                 "example": {"$ref": "#/components/schemas/A"}}
                """);
        assertTrue(VesperaOpenApiMerger.equalAfterRenames(rust, renamed, RENAMES, false));
        // Data (an example) is never rewritten.
        assertFalse(VesperaOpenApiMerger.equalAfterRenames(rust, OpenApiJson.parse(
                OpenApiJson.write(renamed).replace("\"example\":{\"$ref\":\"#/components/schemas/A\"}",
                        "\"example\":{\"$ref\":\"#/components/schemas/vespera_A\"}")), RENAMES, false));
        assertFalse(VesperaOpenApiMerger.equalAfterRenames(rust, rust, RENAMES, false));
    }

    private static Object tree(Random random, int depth) {
        int kind = depth >= 4 ? 3 + random.nextInt(3) : random.nextInt(6);
        switch (kind) {
            case 0, 1 -> {
                Map<String, Object> object = new LinkedHashMap<>();
                int size = random.nextInt(4);
                for (int i = 0; i < size; i++) {
                    String key = KEYS.get(random.nextInt(KEYS.size()));
                    object.put(key, "$ref".equals(key) && random.nextInt(4) > 0
                            ? POINTERS.get(random.nextInt(POINTERS.size())) : tree(random, depth + 1));
                }
                return object;
            }
            case 2 -> {
                List<Object> array = new ArrayList<>();
                int size = random.nextInt(3);
                for (int i = 0; i < size; i++) {
                    array.add(tree(random, depth + 1));
                }
                return array;
            }
            case 3 -> {
                return POINTERS.get(random.nextInt(POINTERS.size()));
            }
            case 4 -> {
                return new OpenApiJson.JsonNumber(random.nextBoolean() ? "1" : "1.0");
            }
            default -> {
                return random.nextBoolean() ? null : Boolean.TRUE;
            }
        }
    }

    /** Change one value somewhere (or nothing, when there is no container to change). */
    private static Object mutate(Object node, Random random) {
        Map<String, Object> object = OpenApiJson.asObject(node);
        if (object != null && !object.isEmpty()) {
            List<String> keys = new ArrayList<>(object.keySet());
            String key = keys.get(random.nextInt(keys.size()));
            Object value = object.get(key);
            if ((OpenApiJson.asObject(value) != null || OpenApiJson.asArray(value) != null) && random.nextBoolean()) {
                mutate(value, random);
            } else {
                object.put(key, POINTERS.get(random.nextInt(POINTERS.size())));
            }
            return node;
        }
        List<Object> array = OpenApiJson.asArray(node);
        if (array != null && !array.isEmpty()) {
            int index = random.nextInt(array.size());
            array.set(index, mutate(array.get(index), random));
            return node;
        }
        return random.nextBoolean() ? POINTERS.get(random.nextInt(POINTERS.size())) : node;
    }
}
