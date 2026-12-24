package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.OpenApiJson.asArray;
import static com.devfive.vespera.bridge.OpenApiJson.asObject;

import io.swagger.v3.oas.models.Components;
import io.swagger.v3.oas.models.OpenAPI;
import io.swagger.v3.oas.models.PathItem;
import io.swagger.v3.oas.models.Paths;
import io.swagger.v3.oas.models.tags.Tag;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Queue;
import java.util.Set;
import java.util.function.BiConsumer;
import java.util.function.Function;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springdoc.core.customizers.OpenApiCustomizer;

/**
 * {@code vespera.bridge.springdoc.mode=merge}: merges every documented Rust
 * app's OpenAPI document into springdoc's default document.
 *
 * <ul>
 *   <li><strong>Paths</strong> the proxy does not serve
 *       ({@code vespera.bridge.include-patterns} / {@code exclude-patterns})
 *       are dropped; a path springdoc (or an earlier app) already documents
 *       keeps that definition (logged).</li>
 *   <li><strong>Webhooks</strong> are added by name like paths, without the
 *       proxy patterns (they are not served routes); a name springdoc already
 *       documents keeps its definition (logged).</li>
 *   <li><strong>Components</strong> are added by name; an identical component
 *       is shared, a different one under a clashing name is renamed
 *       {@code <label>_<name>} ({@code label} = {@code vespera} for the default
 *       app, the app name otherwise) and every {@code $ref} to it rewritten.
 *       "Identical" is decided after those renames: a component that only
 *       matches springdoc's by text but refers to a renamed one is renamed
 *       too. An {@code operationId} in use is renamed the same way
 *       ({@link OperationIds}).</li>
 *   <li>A named app's operations gain a required app-selection header
 *       parameter ({@code vespera.bridge.app-header}, single-value enum) so
 *       "Try it out" reaches that app.</li>
 *   <li>The Rust document's top-level {@code security} is copied onto its
 *       operations that declare none; without one, those operations get an
 *       explicit {@code security: []} when springdoc's document has a
 *       top-level requirement (public Rust routes stay public); its tags are
 *       added when missing.</li>
 *   <li>Into a springdoc document of OpenAPI 3.0 the Rust document goes
 *       {@linkplain OpenApi30 as 3.0}.</li>
 * </ul>
 *
 * <p>Springdoc-only: this class is loaded only when springdoc-openapi is on the
 * classpath. The tree work runs on {@link OpenApiJson} (no Jackson types) and
 * only JSON text crosses into swagger's {@code Json31} mapper, through
 * {@link SwaggerJson31}: the same class works with swagger-core 2.2.x
 * (Jackson 2: springdoc 2.x, 3.0-3.2.0) and swagger-core 3 (Jackson 3:
 * springdoc 3.2.1+).
 */
final class VesperaOpenApiMerger implements OpenApiCustomizer {

    private static final Logger log = LoggerFactory.getLogger(VesperaOpenApiMerger.class);

    static final Set<String> OPERATIONS =
            Set.of("get", "put", "post", "delete", "options", "head", "patch", "trace");

    /** The {@link Components} maps, by their JSON key. */
    private static final List<Section> SECTIONS = List.of(
            section("schemas", Components::getSchemas, Components::setSchemas),
            section("responses", Components::getResponses, Components::setResponses),
            section("parameters", Components::getParameters, Components::setParameters),
            section("examples", Components::getExamples, Components::setExamples),
            section("requestBodies", Components::getRequestBodies, Components::setRequestBodies),
            section("headers", Components::getHeaders, Components::setHeaders),
            section("securitySchemes", Components::getSecuritySchemes, Components::setSecuritySchemes),
            section("links", Components::getLinks, Components::setLinks),
            section("callbacks", Components::getCallbacks, Components::setCallbacks),
            section("pathItems", Components::getPathItems, Components::setPathItems));

    private final VesperaOpenApiSource source;
    private final List<String> apps;
    private final ProxyPathPatterns patterns;
    private final String appHeader;
    private final boolean openApi30;

    VesperaOpenApiMerger(VesperaOpenApiSource source, List<String> apps, ProxyPathPatterns patterns,
                         String appHeader) {
        this(source, apps, patterns, appHeader, false);
    }

    /** @param openApi30 whether springdoc writes its document as OpenAPI 3.0 */
    VesperaOpenApiMerger(VesperaOpenApiSource source, List<String> apps, ProxyPathPatterns patterns,
                         String appHeader, boolean openApi30) {
        this.source = Objects.requireNonNull(source, "source");
        this.apps = List.copyOf(apps);
        this.patterns = Objects.requireNonNull(patterns, "patterns");
        this.appHeader = appHeader == null || appHeader.isBlank() ? "X-Vespera-App" : appHeader.trim();
        this.openApi30 = openApi30;
    }

    @Override
    public void customise(OpenAPI openApi) {
        for (String app : apps) {
            try {
                byte[] json = source.openApiJson(app);
                if (json == null) {
                    log.warn("vespera OpenAPI document of app '{}' not merged: the native library is not "
                            + "initialized (call VesperaBridge.init before the first api-docs request)", app);
                    continue;
                }
                merge(openApi, app, json);
            } catch (Exception | Error failure) {
                // Never let one app's document break springdoc's own: a LinkageError (an
                // incompatible swagger-core / Jackson) or any other failure skips the merge.
                if (isFatal(failure)) {
                    throw (Error) failure;
                }
                log.warn("vespera OpenAPI document of app '{}' not merged: {}", app, failure.toString(),
                        failure);
            }
        }
    }

    /**
     * Errors that must propagate: a {@link VirtualMachineError} (out of memory, ...) and
     * {@code ThreadDeath} (matched by name: deprecated for removal).
     *
     * <p>A {@link StackOverflowError} is not one of them. {@link OpenApiJson#MAX_DEPTH} bounds
     * the nesting, yet the recursive passes (swagger's mapper above all) can still exhaust a
     * small stack. The stack has unwound by the time the error is caught here, and
     * {@link #merge} changes springdoc's document only after its last recursive pass, so
     * skipping that app's document leaves springdoc's own intact.
     */
    static boolean isFatal(Throwable failure) {
        return failure instanceof VirtualMachineError && !(failure instanceof StackOverflowError)
                || "java.lang.ThreadDeath".equals(failure.getClass().getName());
    }

    /** Merge one app's document ({@code json}) into {@code openApi}. */
    void merge(OpenAPI openApi, String app, byte[] json) throws Exception {
        Map<String, Object> spec = asObject(OpenApiJson.parse(json));
        if (spec == null) {
            throw new IllegalArgumentException("not a JSON object");
        }
        if (openApi30) {
            OpenApi30.convert(spec, KEYWORDS);
        }
        boolean named = !AppNameResolver.DEFAULT_APP.equals(app);
        String label = named ? app : "vespera";

        Map<String, PathItem> documented = openApi.getPaths();
        boolean renamedIds = OperationIds.makeUnique(spec, openApi, label,
                path -> patterns.matchesPath(path) && (documented == null || !documented.containsKey(path)));
        Components existing = openApi.getComponents() == null ? new Components() : openApi.getComponents();
        Map<String, String> refRenames = new HashMap<>();
        Map<String, Object> components = asObject(spec.get("components"));
        if (components != null) {
            resolveNames(components, existing, label, refRenames);
        }
        if (!refRenames.isEmpty()) {
            rewriteRefs(spec, refRenames);
            renameSecurityRequirements(spec, securitySchemeRenames(refRenames));
        }
        boolean hostSecured = openApi.getSecurity() != null && !openApi.getSecurity().isEmpty();
        boolean prepared = prepareOperations(spec, named ? app : null, hostSecured);

        // Nothing renamed and no operation changed: swagger reads the document as fetched (no
        // write-back). The clash resolution may still have dropped components identical to
        // springdoc's from the tree; read from the original bytes they come back, and the
        // putIfAbsent below drops them again, so the merged result is the same.
        byte[] merged = refRenames.isEmpty() && !prepared && !renamedIds && !openApi30
                ? json : OpenApiJson.writeUtf8(spec);
        OpenAPI vespera = SwaggerJson31.read(openApi30, merged, OpenAPI.class);
        // Everything above only read `openApi`, and every recursive pass is above: a failure
        // there (also a StackOverflowError, see isFatal) leaves springdoc's document as it was.
        if (vespera.getComponents() != null) {
            if (openApi.getComponents() == null) {
                openApi.setComponents(existing);
            }
            for (Section section : SECTIONS) {
                section.putAll(existing, section.get().apply(vespera.getComponents()));
            }
        }
        mergePaths(openApi, app, vespera.getPaths());
        mergeWebhooks(openApi, app, vespera.getWebhooks());
        mergeTags(openApi, vespera.getTags());
    }

    /** A Rust component whose name springdoc's document already uses. */
    private static final class Clash {
        final Section section;
        final Map<String, Object> entries;
        final String name;
        final Object existing;
        String renamedTo;

        Clash(Section section, Map<String, Object> entries, String name, Object existing) {
            this.section = section;
            this.entries = entries;
            this.name = name;
            this.existing = existing;
        }
    }

    /**
     * Rename the Rust components whose name springdoc already uses for a
     * different component; drop those that are identical (shared).
     *
     * <p>"Identical" is judged on the component <em>after</em> the renames
     * are applied to it, repeated until no new rename appears: a Rust
     * {@code Page} that matches springdoc's {@code Page} textually but whose
     * {@code $ref} to {@code Item} now points at the renamed
     * {@code vespera_Item} is a different component, so it is renamed as
     * well instead of silently adopting springdoc's {@code Item}.
     *
     * <p>The comparison reads the Rust component through the renames
     * ({@link #equalAfterRenames}) instead of rewriting a copy, and a component is
     * compared again only when one of the components it refers to is renamed:
     * any other comparison would give the same answer.
     */
    private void resolveNames(Map<String, Object> components, Components existing,
                              String label, Map<String, String> refRenames) {
        List<Clash> clashes = new ArrayList<>();
        for (Section section : SECTIONS) {
            Map<String, ?> current = section.get().apply(existing);
            Map<String, Object> entries = asObject(components.get(section.key()));
            if (current == null || current.isEmpty() || entries == null) {
                continue;
            }
            for (String name : entries.keySet()) {
                Object clash = current.get(name);
                if (clash != null) {
                    // springdoc's component as swagger's own mapper writes it.
                    Object tree = OpenApiJson.parse(SwaggerJson31.write(openApi30, clash));
                    clashes.add(new Clash(section, entries, name,
                            openApi30 ? OpenApi30.component(section.key(), tree) : tree));
                }
            }
        }
        // The component keys (ref form) -> the clashes whose component refers to them.
        Map<String, List<Clash>> users = new HashMap<>();
        for (Clash clash : clashes) {
            Set<String> refs = new HashSet<>();
            collectRefs(clash.entries.get(clash.name), refs, KEYWORDS);
            for (String ref : refs) {
                users.computeIfAbsent(ref, key -> new ArrayList<>()).add(clash);
            }
        }
        Set<String> given = new HashSet<>();
        Queue<Clash> unchecked = new ArrayDeque<>(clashes);
        for (Clash clash; (clash = unchecked.poll()) != null; ) {
            if (clash.renamedTo != null
                    || equalAfterRenames(clash.entries.get(clash.name), clash.existing, refRenames)) {
                continue; // identical (so far): reuse springdoc's component
            }
            clash.renamedTo = freeName(clash, given, section(existing, clash.section), label);
            String from = ref(clash.section.key(), clash.name);
            refRenames.put(from, ref(clash.section.key(), clash.renamedTo));
            unchecked.addAll(users.getOrDefault(from, List.of()));
        }
        for (Clash clash : clashes) {
            Object value = clash.entries.remove(clash.name);
            if (clash.renamedTo != null) {
                clash.entries.put(clash.renamedTo, value);
            }
        }
    }

    private static Map<String, ?> section(Components components, Section section) {
        return section.get().apply(components);
    }

    /**
     * {@code <label>_<name>}, suffixed {@code _2}, {@code _3}, ... until no name in the section clashes,
     * nor one {@code given} to another component ({@link #ref} form).
     */
    private static String freeName(Clash clash, Set<String> given, Map<String, ?> existing, String label) {
        String candidate = label + "_" + clash.name;
        for (int n = 2; existing.containsKey(candidate) || clash.entries.containsKey(candidate)
                || !given.add(ref(clash.section.key(), candidate)); n++) {
            candidate = label + "_" + clash.name + "_" + n;
        }
        return candidate;
    }

    private static String ref(String section, String name) {
        return "#/components/" + section + "/" + name.replace("~", "~0").replace("/", "~1");
    }

    /**
     * Rewrite the renamed pointers in place: the value of each {@code $ref} key and
     * each {@code discriminator.mapping} value. Any other string that merely equals
     * a pointer (an example, a default, an enum member, a description, a constant in a
     * Link Object's {@code parameters} or {@code requestBody}) is left alone.
     */
    static void rewriteRefs(Object node, Map<String, String> renames) {
        rewriteRefs(node, renames, KEYWORDS);
    }

    /**
     * Keys whose value maps names (a schema, a property, a component, a path, ...)
     * to schema-like objects: the keys there are names, not keywords, so a property
     * called {@code example} or {@code default} still gets its {@code $ref}s rewritten.
     */
    private static final Set<String> NAME_MAPS = Set.of("properties", "patternProperties", "dependentSchemas",
            "dependencies", "$defs", "definitions", "schemas", "responses", "parameters", "examples", "requestBodies",
            "headers", "securitySchemes", "callbacks", "pathItems", "paths", "webhooks", "content",
            "encoding");

    /** Walk mode: the keys of the object are the keywords of a schema-like object. */
    static final int KEYWORDS = 0;
    /** Walk mode: the keys are names (a {@link #NAME_MAPS name map}); each value is walked as {@link #KEYWORDS}. */
    private static final int NAMES = 1;
    /** Walk mode: the keys are link names (a {@code links} map); each value is a Link Object ({@link #LINK}). */
    private static final int LINK_NAMES = 2;
    /**
     * Walk mode: the keys are the fields of a Link Object. Its {@code parameters} (a map of
     * parameter name to a constant or a runtime expression) and its {@code requestBody} (a
     * constant or a runtime expression) are data: a constant there may be any JSON, also an
     * object with a {@code $ref} member, which is not a Reference Object.
     */
    static final int LINK = 3;

    /** Whether the keys of an object walked as {@code mode} are names, not keywords. */
    static boolean keysAreNames(int mode) {
        return mode == NAMES || mode == LINK_NAMES;
    }

    /** The mode the value of {@code key} is walked in, {@code key} being in an object walked as {@code mode}. */
    static int valueMode(int mode, String key) {
        if (mode == NAMES) {
            return KEYWORDS;
        }
        if (mode == LINK_NAMES) {
            return LINK;
        }
        // "links" of a Response Object or of components; never a property name (those are NAMES keys).
        if ("links".equals(key)) {
            return LINK_NAMES;
        }
        return NAME_MAPS.contains(key) ? NAMES : KEYWORDS;
    }

    /**
     * Keys whose value is data (an example, a default, an enum or const member, an
     * extension): nothing inside them is a pointer. {@code examples} is data only as
     * an array (a JSON Schema list); as an object it is a {@link #NAME_MAPS name map}.
     * In a Link Object ({@link #LINK}) {@code parameters} and {@code requestBody} are data too.
     */
    static boolean isDataKeyword(int mode, String key, Object value) {
        if (mode == LINK && ("parameters".equals(key) || "requestBody".equals(key))) {
            return true;
        }
        return "example".equals(key) || "default".equals(key) || "enum".equals(key) || "const".equals(key)
                || "value".equals(key) || key.startsWith("x-")
                || ("examples".equals(key) && value instanceof List);
    }

    private static void rewriteRefs(Object node, Map<String, String> renames, int mode) {
        Map<String, Object> object = asObject(node);
        List<Object> array = asArray(node);
        if (object != null) {
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String key = entry.getKey();
                Object value = entry.getValue();
                Map<String, Object> mapping = "discriminator".equals(key) && asObject(value) != null
                        ? asObject(asObject(value).get("mapping")) : null;
                if (keysAreNames(mode)) {
                    rewriteRefs(value, renames, valueMode(mode, key));
                } else if (value instanceof String pointer && "$ref".equals(key)) {
                    entry.setValue(renamedPointer(pointer, renames));
                } else if (mapping != null) {
                    for (Map.Entry<String, Object> target : mapping.entrySet()) {
                        if (target.getValue() instanceof String pointer) {
                            target.setValue(renamedPointer(pointer, renames));
                        }
                    }
                } else if (!isDataKeyword(mode, key, value)) {
                    rewriteRefs(value, renames, valueMode(mode, key));
                }
            }
        } else if (array != null) {
            for (Object element : array) {
                rewriteRefs(element, renames, KEYWORDS);
            }
        }
    }

    /**
     * Whether {@code node}, with {@link #rewriteRefs} applied, would equal {@code other}
     * ({@link Object#equals}), without copying or changing {@code node}: the same walk, the
     * same pointer positions ({@code $ref} values, {@code discriminator.mapping} values).
     */
    static boolean equalAfterRenames(Object node, Object other, Map<String, String> renames) {
        return equalAfterRenames(node, other, renames, KEYWORDS);
    }

    private static boolean equalAfterRenames(Object node, Object other, Map<String, String> renames, int mode) {
        Map<String, Object> object = asObject(node);
        if (object != null) {
            Map<String, Object> that = asObject(other);
            if (that == null || that.size() != object.size()) {
                return false;
            }
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String key = entry.getKey();
                Object theirs = that.get(key);
                if (theirs == null && !that.containsKey(key)) {
                    return false;
                }
                if (!entryEqualAfterRenames(key, entry.getValue(), theirs, renames, mode)) {
                    return false;
                }
            }
            return true;
        }
        List<Object> array = asArray(node);
        if (array != null) {
            List<Object> that = asArray(other);
            if (that == null || that.size() != array.size()) {
                return false;
            }
            for (int i = 0; i < array.size(); i++) {
                if (!equalAfterRenames(array.get(i), that.get(i), renames, KEYWORDS)) {
                    return false;
                }
            }
            return true;
        }
        return Objects.equals(node, other);
    }

    /** One object entry of {@link #equalAfterRenames}, branching exactly like {@link #rewriteRefs}. */
    private static boolean entryEqualAfterRenames(String key, Object value, Object theirs,
                                                  Map<String, String> renames, int mode) {
        if (keysAreNames(mode)) {
            return equalAfterRenames(value, theirs, renames, valueMode(mode, key));
        }
        if (value instanceof String pointer && "$ref".equals(key)) {
            return renamedPointer(pointer, renames).equals(theirs);
        }
        Map<String, Object> discriminator = "discriminator".equals(key) ? asObject(value) : null;
        Map<String, Object> mapping = discriminator != null ? asObject(discriminator.get("mapping")) : null;
        if (mapping != null) {
            // rewriteRefs rewrites the mapping's string values and nothing else in the discriminator.
            Map<String, Object> that = asObject(theirs);
            if (that == null || that.size() != discriminator.size()) {
                return false;
            }
            for (Map.Entry<String, Object> entry : discriminator.entrySet()) {
                Object other = that.get(entry.getKey());
                if (other == null && !that.containsKey(entry.getKey())) {
                    return false;
                }
                boolean equal = "mapping".equals(entry.getKey())
                        ? mappingEqualAfterRenames(mapping, other, renames)
                        : Objects.equals(entry.getValue(), other);
                if (!equal) {
                    return false;
                }
            }
            return true;
        }
        if (isDataKeyword(mode, key, value)) {
            return Objects.equals(value, theirs);
        }
        return equalAfterRenames(value, theirs, renames, valueMode(mode, key));
    }

    private static boolean mappingEqualAfterRenames(Map<String, Object> mapping, Object theirs,
                                                    Map<String, String> renames) {
        Map<String, Object> that = asObject(theirs);
        if (that == null || that.size() != mapping.size()) {
            return false;
        }
        for (Map.Entry<String, Object> entry : mapping.entrySet()) {
            Object other = that.get(entry.getKey());
            if (other == null && !that.containsKey(entry.getKey())) {
                return false;
            }
            Object value = entry.getValue() instanceof String pointer
                    ? renamedPointer(pointer, renames) : entry.getValue();
            if (!Objects.equals(value, other)) {
                return false;
            }
        }
        return true;
    }

    /** The component keys of every pointer {@link #rewriteRefs} would rewrite in {@code node}. */
    private static void collectRefs(Object node, Set<String> out, int mode) {
        Map<String, Object> object = asObject(node);
        List<Object> array = asArray(node);
        if (object != null) {
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                String key = entry.getKey();
                Object value = entry.getValue();
                Map<String, Object> mapping = "discriminator".equals(key) && asObject(value) != null
                        ? asObject(asObject(value).get("mapping")) : null;
                if (keysAreNames(mode)) {
                    collectRefs(value, out, valueMode(mode, key));
                } else if (value instanceof String pointer && "$ref".equals(key)) {
                    addComponentKey(pointer, out);
                } else if (mapping != null) {
                    for (Object target : mapping.values()) {
                        if (target instanceof String pointer) {
                            addComponentKey(pointer, out);
                        }
                    }
                } else if (!isDataKeyword(mode, key, value)) {
                    collectRefs(value, out, valueMode(mode, key));
                }
            }
        } else if (array != null) {
            for (Object element : array) {
                collectRefs(element, out, KEYWORDS);
            }
        }
    }

    private static void addComponentKey(String pointer, Set<String> out) {
        int nameEnd = componentNameEnd(pointer);
        if (nameEnd >= 0) {
            out.add(componentKey(pointer, nameEnd));
        }
    }

    /**
     * The renamed pointer for a textual {@code $ref} value, or the value itself when it was not
     * renamed. The lookup uses the {@link #canonicalPointer canonical} form (Rust percent-encodes
     * the component name, {@code My%20Dto}, while the renames are keyed by the plain name); the
     * rewritten value is encoded the way Rust writes its own {@code $ref}s.
     */
    private static String renamedPointer(String pointer, Map<String, String> renames) {
        int nameEnd = componentNameEnd(pointer);
        if (nameEnd < 0) {
            return pointer;
        }
        String target = renames.get(componentKey(pointer, nameEnd));
        return target == null ? pointer : encodedPointer(target) + pointer.substring(nameEnd);
    }

    private static final String COMPONENTS = "#/components/";

    /**
     * The end of the component-name segment of a {@code #/components/<section>/<name>[/...]}
     * pointer, or {@code -1} for any other pointer. A pointer <em>into</em> a component
     * ({@code #/components/schemas/Page/properties/items}) names the component by that
     * segment, so it follows the component's rename too.
     */
    private static int componentNameEnd(String pointer) {
        if (!pointer.startsWith(COMPONENTS)) {
            return -1;
        }
        int sectionEnd = pointer.indexOf('/', COMPONENTS.length());
        if (sectionEnd < 0) {
            return -1;
        }
        int nameEnd = pointer.indexOf('/', sectionEnd + 1);
        return nameEnd < 0 ? pointer.length() : nameEnd;
    }

    /**
     * The rename key ({@link #ref} form) of the component {@code pointer} names; {@code nameEnd}
     * is its {@link #componentNameEnd}. The name segment is percent-decoded,
     * JSON-pointer-unescaped and escaped again, so Rust's {@code escape_schema_name} output
     * ({@code My%20Dto}, {@code Pet~1Dog}) maps to the same key as the plain name
     * ({@code My Dto}, {@code Pet/Dog}).
     */
    private static String componentKey(String pointer, int nameEnd) {
        int nameStart = pointer.lastIndexOf('/', nameEnd - 1) + 1;
        if (isPlainSegment(pointer, nameStart, nameEnd)) {
            // Nothing to decode or unescape: the segment already is its canonical form, and a
            // pointer to the component itself is its own key (no allocation).
            return nameEnd == pointer.length() ? pointer : pointer.substring(0, nameEnd);
        }
        String name = unescape(percentDecode(pointer.substring(nameStart, nameEnd)));
        return pointer.substring(0, nameStart) + name.replace("~", "~0").replace("/", "~1");
    }

    /** Whether {@code pointer[start, end)} has no {@code %} (percent-encoding) and no {@code ~} (pointer escape). */
    private static boolean isPlainSegment(String pointer, int start, int end) {
        for (int i = start; i < end; i++) {
            char c = pointer.charAt(i);
            if (c == '%' || c == '~') {
                return false;
            }
        }
        return true;
    }

    /**
     * The canonical form of a {@code $ref}: for a pointer to (or into) a component, its
     * {@link #componentKey component key} followed by the rest of the pointer as written; any
     * other pointer unchanged.
     */
    static String canonicalPointer(String pointer) {
        int nameEnd = componentNameEnd(pointer);
        if (nameEnd < 0) {
            return pointer;
        }
        String key = componentKey(pointer, nameEnd);
        return nameEnd == pointer.length() ? key : key + pointer.substring(nameEnd);
    }

    /** The inverse of {@link #canonicalPointer} for a pointer built by {@link #ref}: the name segment percent-encoded as Rust does. */
    static String encodedPointer(String pointer) {
        int slash = pointer.lastIndexOf('/');
        StringBuilder out = new StringBuilder(pointer.substring(0, slash + 1));
        for (byte b : pointer.substring(slash + 1).getBytes(StandardCharsets.UTF_8)) {
            int c = b & 0xFF;
            if (isUnreserved(c) || c == '~') {
                out.append((char) c);
            } else {
                out.append('%').append(HEX_DIGITS.charAt(c >> 4)).append(HEX_DIGITS.charAt(c & 0x0F));
            }
        }
        return out.toString();
    }

    private static final String HEX_DIGITS = "0123456789ABCDEF";

    /** {@code [A-Za-z0-9._-]}: the bytes {@code escape_schema_name} leaves as they are. */
    private static boolean isUnreserved(int c) {
        return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
                || c == '-' || c == '.' || c == '_';
    }

    /** RFC 3986 percent-decoding; a {@code %} not followed by two hex digits is kept as written. */
    static String percentDecode(String text) {
        if (text.indexOf('%') < 0) {
            return text;
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        int i = 0;
        while (i < text.length()) {
            int high = text.charAt(i) == '%' && i + 2 < text.length() ? hexValue(text.charAt(i + 1)) : -1;
            int low = high < 0 ? -1 : hexValue(text.charAt(i + 2));
            if (low >= 0) {
                out.write(high << 4 | low);
                i += 3;
            } else {
                int codePoint = text.codePointAt(i);
                out.writeBytes(new String(Character.toChars(codePoint)).getBytes(StandardCharsets.UTF_8));
                i += Character.charCount(codePoint);
            }
        }
        return out.toString(StandardCharsets.UTF_8);
    }

    private static int hexValue(char c) {
        if (c >= '0' && c <= '9') {
            return c - '0';
        }
        if (c >= 'a' && c <= 'f') {
            return c - 'a' + 10;
        }
        return c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1;
    }

    /** The renamed security schemes ({@code old name → new name}) among {@code refRenames}. */
    static Map<String, String> securitySchemeRenames(Map<String, String> refRenames) {
        String prefix = "#/components/securitySchemes/";
        Map<String, String> names = new HashMap<>();
        refRenames.forEach((from, to) -> {
            if (from.startsWith(prefix) && to.startsWith(prefix)) {
                names.put(unescape(from.substring(prefix.length())), unescape(to.substring(prefix.length())));
            }
        });
        return names;
    }

    private static String unescape(String pointerToken) {
        return pointerToken.replace("~1", "/").replace("~0", "~");
    }

    /**
     * Security requirement objects reference schemes by <em>key</em>
     * ({@code [{"bearer": []}]}), not by {@code $ref}: rename those keys in
     * the document-level {@code security} and in every operation's, including
     * the operations of webhooks and of callbacks (a callback is an
     * expression-to-path-item map, like {@code paths}), and the reusable
     * {@code components.pathItems} and {@code components.callbacks} that the
     * merge copies into the host document.
     */
    private static void renameSecurityRequirements(Map<String, Object> spec, Map<String, String> renames) {
        if (renames.isEmpty()) {
            return;
        }
        renameRequirementKeys(spec.get("security"), renames);
        renameInPathItems(spec.get("paths"), renames);
        renameInPathItems(spec.get("webhooks"), renames);
        Map<String, Object> components = asObject(spec.get("components"));
        if (components != null) {
            renameInPathItems(components.get("pathItems"), renames);
            renameInCallbacks(components.get("callbacks"), renames);
        }
    }

    /** {@link #renameSecurityRequirements} for the path items of a {@code paths} / {@code webhooks} / callback map. */
    private static void renameInPathItems(Object pathItems, Map<String, String> renames) {
        Map<String, Object> items = asObject(pathItems);
        if (items == null) {
            return;
        }
        for (Object item : items.values()) {
            Map<String, Object> pathItem = asObject(item);
            if (pathItem == null) {
                continue;
            }
            for (String method : OPERATIONS) {
                Map<String, Object> operation = asObject(pathItem.get(method));
                if (operation != null) {
                    renameRequirementKeys(operation.get("security"), renames);
                    renameInCallbacks(operation.get("callbacks"), renames);
                }
            }
        }
    }

    /** {@link #renameSecurityRequirements} for a map of named callbacks (each one an expression-to-path-item map). */
    private static void renameInCallbacks(Object callbacks, Map<String, String> renames) {
        Map<String, Object> named = asObject(callbacks);
        if (named != null) {
            for (Object callback : named.values()) {
                renameInPathItems(callback, renames);
            }
        }
    }

    private static void renameRequirementKeys(Object security, Map<String, String> renames) {
        List<Object> requirements = asArray(security);
        if (requirements == null) {
            return;
        }
        for (Object requirement : requirements) {
            Map<String, Object> object = asObject(requirement);
            if (object == null) {
                continue;
            }
            boolean touched = false;
            for (String key : renames.keySet()) {
                touched |= object.containsKey(key);
            }
            if (!touched) {
                continue;
            }
            // Rebuild in order so the requirement keeps its key order.
            Map<String, Object> entries = new LinkedHashMap<>();
            object.forEach((key, value) -> entries.put(renames.getOrDefault(key, key), value));
            object.clear();
            object.putAll(entries);
        }
    }

    /**
     * Copy the document-level {@code security} onto operations without one
     * (or, when the Rust document has none but {@code hostSecured} — springdoc's
     * document declares a top-level requirement that would otherwise apply
     * to them — set {@code security: []}) and, for a named app, add the
     * app-selection header parameter. Returns whether any operation changed.
     */
    private boolean prepareOperations(Map<String, Object> spec, String namedApp, boolean hostSecured) {
        Object security = spec.get("security");
        boolean copySecurity = asArray(security) != null && !asArray(security).isEmpty();
        boolean markPublic = !copySecurity && hostSecured;
        if (!copySecurity && !markPublic && namedApp == null) {
            return false;
        }
        boolean changed = prepareItems(spec.get("paths"), security, copySecurity, markPublic, namedApp);
        // Webhooks are called by the server, never through the proxy: they get
        // the security defaults, not the app-selection header.
        return prepareItems(spec.get("webhooks"), security, copySecurity, markPublic, null) | changed;
    }

    private boolean prepareItems(Object items, Object security, boolean copySecurity, boolean markPublic,
                              String namedApp) {
        Map<String, Object> objects = asObject(items);
        if (objects == null) {
            return false;
        }
        boolean changed = false;
        for (Object item : objects.values()) {
            Map<String, Object> pathItem = asObject(item);
            if (pathItem == null) {
                continue;
            }
            for (String method : OPERATIONS) {
                Map<String, Object> operation = asObject(pathItem.get(method));
                if (operation == null) {
                    continue;
                }
                if (copySecurity && !operation.containsKey("security")) {
                    operation.put("security", OpenApiJson.deepCopy(security));
                    changed = true;
                } else if (markPublic && !operation.containsKey("security")) {
                    operation.put("security", new ArrayList<>());
                    changed = true;
                }
                // An operation that already declares the header (any case) keeps its own
                // parameter: OpenAPI requires name + in to be unique.
                if (namedApp != null && !declaresHeader(operation, appHeader)) {
                    List<Object> parameters = asArray(operation.get("parameters"));
                    if (parameters == null) {
                        parameters = new ArrayList<>();
                        operation.put("parameters", parameters);
                    }
                    Map<String, Object> schema = new LinkedHashMap<>();
                    schema.put("type", "string");
                    schema.put("enum", new ArrayList<>(List.of(namedApp)));
                    Map<String, Object> parameter = new LinkedHashMap<>();
                    parameter.put("name", appHeader);
                    parameter.put("in", "header");
                    parameter.put("required", Boolean.TRUE);
                    parameter.put("description", "Selects the vespera app '" + namedApp + "'.");
                    parameter.put("schema", schema);
                    parameters.add(parameter);
                    changed = true;
                }
            }
        }
        return changed;
    }

    /** Whether {@code operation} already declares a header parameter {@code name} (any case). */
    private static boolean declaresHeader(Map<String, Object> operation, String name) {
        List<Object> list = asArray(operation.get("parameters"));
        if (list == null) {
            return false;
        }
        for (Object element : list) {
            Map<String, Object> parameter = asObject(element);
            if (parameter != null && "header".equals(parameter.get("in"))
                    && parameter.get("name") instanceof String declared && name.equalsIgnoreCase(declared)) {
                return true;
            }
        }
        return false;
    }

    private void mergePaths(OpenAPI openApi, String app, Paths paths) {
        if (paths == null || paths.isEmpty()) {
            return;
        }
        if (openApi.getPaths() == null) {
            openApi.setPaths(new Paths());
        }
        List<String> clashes = new ArrayList<>();
        for (Map.Entry<String, PathItem> entry : paths.entrySet()) {
            String path = entry.getKey();
            if (!patterns.matchesPath(path)) {
                continue;
            }
            if (openApi.getPaths().containsKey(path)) {
                clashes.add(path);
                continue;
            }
            openApi.getPaths().addPathItem(path, entry.getValue());
        }
        if (!clashes.isEmpty()) {
            log.warn("vespera app '{}': paths already documented by springdoc were not merged: {}", app, clashes);
        }
    }

    /**
     * Webhooks (outbound callbacks the app documents, not routes) are merged
     * by name like paths, without the proxy's include / exclude patterns (those
     * match served paths, never a webhook name). A name springdoc already
     * documents keeps its definition.
     */
    private static void mergeWebhooks(OpenAPI openApi, String app, Map<String, PathItem> webhooks) {
        if (webhooks == null || webhooks.isEmpty()) {
            return;
        }
        if (openApi.getWebhooks() == null) {
            openApi.setWebhooks(new LinkedHashMap<>());
        }
        List<String> clashes = new ArrayList<>();
        for (Map.Entry<String, PathItem> entry : webhooks.entrySet()) {
            if (openApi.getWebhooks().containsKey(entry.getKey())) {
                clashes.add(entry.getKey());
                continue;
            }
            openApi.getWebhooks().put(entry.getKey(), entry.getValue());
        }
        if (!clashes.isEmpty()) {
            log.warn("vespera app '{}': webhooks already documented by springdoc were not merged: {}", app, clashes);
        }
    }

    private static void mergeTags(OpenAPI openApi, List<Tag> tags) {
        if (tags == null || tags.isEmpty()) {
            return;
        }
        // The names already present (springdoc's, then each one added here): O(T) instead of a
        // scan of the host's tags per Rust tag. A null name is a name too (HashSet holds it).
        Set<String> present = new HashSet<>();
        if (openApi.getTags() != null) {
            for (Tag existing : openApi.getTags()) {
                present.add(existing.getName());
            }
        }
        for (Tag tag : tags) {
            if (present.add(tag.getName())) {
                openApi.addTagsItem(tag);
            }
        }
    }

    private static <T> Section section(String key, Function<Components, Map<String, T>> get,
                                       BiConsumer<Components, Map<String, T>> set) {
        @SuppressWarnings({"unchecked", "rawtypes"})
        Function<Components, Map<String, ?>> getter = (Function) get;
        @SuppressWarnings({"unchecked", "rawtypes"})
        BiConsumer<Components, Map<String, ?>> setter = (BiConsumer) set;
        return new Section(key, getter, setter);
    }

    /** One {@link Components} map. */
    private record Section(String key, Function<Components, Map<String, ?>> get,
                           BiConsumer<Components, Map<String, ?>> set) {

        /** Add {@code entries} not already present in {@code target}. */
        @SuppressWarnings({"unchecked", "rawtypes"})
        void putAll(Components target, Map<String, ?> entries) {
            if (entries == null || entries.isEmpty()) {
                return;
            }
            Map current = get.apply(target);
            if (current == null) {
                current = new LinkedHashMap<>();
                set.accept(target, current);
            }
            for (Map.Entry<String, ?> entry : entries.entrySet()) {
                current.putIfAbsent(entry.getKey(), entry.getValue());
            }
        }
    }
}
