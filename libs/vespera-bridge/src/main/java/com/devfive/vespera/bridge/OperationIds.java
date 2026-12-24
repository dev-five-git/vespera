package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.OpenApiJson.asArray;
import static com.devfive.vespera.bridge.OpenApiJson.asObject;

import io.swagger.v3.oas.models.Components;
import io.swagger.v3.oas.models.OpenAPI;
import io.swagger.v3.oas.models.Operation;
import io.swagger.v3.oas.models.PathItem;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Predicate;

/**
 * Keeps the {@code operationId}s of a document {@link VesperaOpenApiMerger} merges into unique, as
 * OpenAPI requires: client generators name their methods by them, and a Rust {@code fn list} and a
 * Java {@code list()} are a common pair. An id springdoc's document (or an earlier app's) uses
 * already becomes {@code <label>_<id>} in the Rust document, like the name of a clashing component,
 * and the document's links to that operation follow it.
 */
final class OperationIds {

    private OperationIds() {
    }

    /**
     * Rename the ids of {@code spec} that {@code host} uses; returns whether there are any.
     *
     * @param merged whether a path of {@code spec} will be merged: the ids of the others do not count
     */
    static boolean makeUnique(Map<String, Object> spec, OpenAPI host, String label, Predicate<String> merged) {
        Set<String> taken = new HashSet<>();
        addIds(host.getPaths(), taken);
        addIds(host.getWebhooks(), taken);
        Components shared = host.getComponents();
        if (shared != null) {
            addIds(shared.getPathItems(), taken);
            addCallbackIds(shared.getCallbacks(), taken);
        }
        List<Map<String, Object>> operations = new ArrayList<>();
        addOperations(spec.get("paths"), operations, merged);
        Map<String, PathItem> webhooks = host.getWebhooks();
        addOperations(spec.get("webhooks"), operations, name -> webhooks == null || !webhooks.containsKey(name));
        Map<String, Object> components = asObject(spec.get("components"));
        if (components != null) {
            addOperations(components.get("pathItems"), operations, name -> true);
            addCallbackOperations(components.get("callbacks"), operations);
        }
        Set<Object> own = new HashSet<>();
        for (Map<String, Object> operation : operations) {
            own.add(operation.get("operationId"));
        }
        Map<String, String> renames = new HashMap<>();
        for (Map<String, Object> operation : operations) {
            if (operation.get("operationId") instanceof String id && taken.contains(id)) {
                String renamed = renames.get(id);
                if (renamed == null) {
                    renamed = label + "_" + id;
                    for (int n = 2; taken.contains(renamed) || !own.add(renamed); n++) {
                        renamed = label + "_" + id + "_" + n;
                    }
                    renames.put(id, renamed);
                }
                operation.put("operationId", renamed);
            }
        }
        if (renames.isEmpty()) {
            return false;
        }
        renameInLinks(spec, renames, VesperaOpenApiMerger.KEYWORDS);
        return true;
    }

    private static void addIds(Map<String, PathItem> items, Set<String> ids) {
        if (items == null) {
            return;
        }
        for (PathItem item : items.values()) {
            for (Operation operation : item.readOperations()) {
                if (operation.getOperationId() != null) {
                    ids.add(operation.getOperationId());
                }
                addCallbackIds(operation.getCallbacks(), ids);
            }
        }
    }

    private static void addCallbackIds(Map<String, ? extends Map<String, PathItem>> callbacks, Set<String> ids) {
        if (callbacks != null) {
            for (Map<String, PathItem> callback : callbacks.values()) {
                addIds(callback, ids);
            }
        }
    }

    /** The operations of a {@code paths} / {@code webhooks} / callback map, for the keys {@code counts} accepts. */
    private static void addOperations(Object pathItems, List<Map<String, Object>> out, Predicate<String> counts) {
        Map<String, Object> items = asObject(pathItems);
        if (items == null) {
            return;
        }
        for (Map.Entry<String, Object> entry : items.entrySet()) {
            Map<String, Object> item = asObject(entry.getValue());
            if (item == null || !counts.test(entry.getKey())) {
                continue;
            }
            for (String method : VesperaOpenApiMerger.OPERATIONS) {
                Map<String, Object> operation = asObject(item.get(method));
                if (operation != null) {
                    out.add(operation);
                    addCallbackOperations(operation.get("callbacks"), out);
                }
            }
        }
    }

    private static void addCallbackOperations(Object callbacks, List<Map<String, Object>> out) {
        Map<String, Object> named = asObject(callbacks);
        if (named != null) {
            for (Object callback : named.values()) {
                addOperations(callback, out, expression -> true);
            }
        }
    }

    /** The {@code operationId} of every Link Object below {@code node}, an object walked as {@code mode}. */
    private static void renameInLinks(Object node, Map<String, String> renames, int mode) {
        Map<String, Object> object = asObject(node);
        List<Object> array = asArray(node);
        if (object != null) {
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String key = entry.getKey();
                Object value = entry.getValue();
                if (mode == VesperaOpenApiMerger.LINK && "operationId".equals(key)) {
                    entry.setValue(value instanceof String id ? renames.getOrDefault(id, id) : value);
                } else if (VesperaOpenApiMerger.keysAreNames(mode)
                        || !VesperaOpenApiMerger.isDataKeyword(mode, key, value)) {
                    renameInLinks(value, renames, VesperaOpenApiMerger.valueMode(mode, key));
                }
            }
        } else if (array != null) {
            for (Object element : array) {
                renameInLinks(element, renames, VesperaOpenApiMerger.KEYWORDS);
            }
        }
    }
}
