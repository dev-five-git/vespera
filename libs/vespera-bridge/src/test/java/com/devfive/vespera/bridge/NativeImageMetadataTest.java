package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.springframework.aot.hint.ExecutableHint;
import org.springframework.aot.hint.ExecutableMode;
import org.springframework.aot.hint.RuntimeHints;
import org.springframework.aot.hint.TypeHint;
import org.springframework.aot.hint.TypeReference;
import org.springframework.context.annotation.ImportRuntimeHints;

/**
 * Keeps the GraalVM native-image reachability metadata shipped in the JAR
 * ({@code META-INF/native-image/kr.devfive/vespera-bridge/}) honest.
 *
 * <p>A native image only answers JNI {@code FindClass} / {@code GetMethodID} /
 * {@code ThrowNew} for what that metadata registers, and the miss surfaces only
 * at run time inside the native image (the streaming method cache falls back,
 * {@code ThrowNew} fails silently). So this test reads the Rust sources of
 * {@code crates/vespera_jni} and requires every JNI lookup there to be
 * registered: a new lookup without metadata fails here, in the ordinary
 * {@code ./gradlew test}, instead of in somebody's native build.
 */
class NativeImageMetadataTest {

    private static final String METADATA_DIR = "META-INF/native-image/kr.devfive/vespera-bridge/";

    /** {@code crates/vespera_jni/src}, relative to this Gradle project. */
    private static final Path JNI_SOURCES = Paths.get("..", "..", "crates", "vespera_jni", "src");

    /**
     * The {@code jni} crate version the internal lookups below were audited
     * against. Its own bindings ({@code bind_java_type!}) resolve these classes
     * and their methods by name — e.g. {@code Env::throw_new} looks up
     * {@code Throwable} through the thread context class loader — so a bump of
     * the dependency needs a re-audit (run the demo-app E2E suite under
     * {@code -agentlib:native-image-agent} and diff its {@code jni-config.json}).
     */
    private static final String AUDITED_JNI_CRATE = "0.22";

    /**
     * Every type the {@code jni} crate binds ({@code bind_java_type!} in
     * {@code src/objects} and {@code src/exceptions.rs}). Its bindings resolve
     * ALL their methods on first use and its exception matching
     * ({@code jni_try!}) looks classes up through those same bindings, so one
     * unregistered member makes the lookup fail inside its own error handling
     * and recurse until the request thread's stack overflows (seen in a native
     * image as a {@code StackOverflowError} in {@code JNIFunctions.ExceptionCheck}
     * on the second bidirectional upload). Registered with all public members.
     */
    private static final Set<String> JNI_CRATE_CLASSES = Set.of(
            "java.lang.Object", "java.lang.String", "java.lang.CharSequence", "java.lang.Class",
            "java.lang.ClassLoader", "java.lang.Thread", "java.lang.Throwable",
            "java.lang.StackTraceElement", "java.nio.ByteBuffer",
            "java.util.Collection", "java.util.Iterator", "java.util.List", "java.util.Map",
            "java.util.Map$Entry", "java.util.Set",
            "java.lang.ArrayIndexOutOfBoundsException", "java.lang.ArrayStoreException",
            "java.lang.ClassCircularityError", "java.lang.ClassFormatError",
            "java.lang.ClassNotFoundException", "java.lang.ExceptionInInitializerError",
            "java.lang.IllegalArgumentException", "java.lang.IllegalMonitorStateException",
            "java.lang.InstantiationException", "java.lang.LinkageError",
            "java.lang.NoClassDefFoundError", "java.lang.NoSuchFieldError", "java.lang.NoSuchMethodError",
            "java.lang.NumberFormatException", "java.lang.OutOfMemoryError", "java.lang.RuntimeException",
            "java.lang.SecurityException", "java.lang.StringIndexOutOfBoundsException");

    /** Array classes the {@code jni} crate's array bindings look up. */
    private static final Set<String> JNI_CRATE_ARRAY_CLASSES = Set.of(
            "java.lang.Object[]", "java.lang.String[]", "java.lang.Throwable[]",
            "java.lang.StackTraceElement[]", "boolean[]", "byte[]");

    /**
     * Every JNI API on {@code jni::Env} that resolves a class, method or field
     * by name — each call site must be explained by an extraction rule below.
     */
    private static final Pattern LOOKUP_CALL = Pattern.compile(
            "\\.(find_class|load_class|lookup_class|get_method_id|get_static_method_id|get_field_id"
                    + "|get_static_field_id|call_method|call_static_method|call_nonvirtual_method"
                    + "|new_object|get_field|set_field|get_static_field|set_static_field|throw_new"
                    + "|throw|register_native_methods|is_instance_of)\\s*\\(");

    /** {@code CachedMethod::resolve(env, jni_str!(class), jni_str!(name), jni_sig!(sig))}. */
    private static final Pattern RESOLVE = Pattern.compile(
            "CachedMethod::resolve\\(\\s*\\w+\\s*,\\s*jni_str!\\(\\s*\"([^\"]+)\"\\s*\\)\\s*,"
                    + "\\s*jni_str!\\(\\s*\"([^\"]+)\"\\s*\\)\\s*,\\s*jni_sig!\\(\\s*\"([^\"]+)\"\\s*\\)");

    /** {@code env.call_method(obj, jni_str!(name), jni_sig!(sig), ..)} (checked fallback). */
    private static final Pattern CALL_METHOD = Pattern.compile(
            "\\.call_method\\(\\s*[\\w.&()]+\\s*,\\s*jni_str!\\(\\s*\"([^\"]+)\"\\s*\\)\\s*,"
                    + "\\s*jni_sig!\\(\\s*\"([^\"]+)\"\\s*\\)");

    /** {@code env.throw_new(jni_str!(class), ..)}. */
    private static final Pattern THROW_NEW = Pattern.compile(
            "\\.throw_new\\(\\s*(?:jni::)?jni_str!\\(\\s*\"([^\"]+)\"\\s*\\)");

    /** {@code env.throw_new(CLASS_CONST, ..)}, resolved through {@link #CLASS_CONST}. */
    private static final Pattern THROW_NEW_CONST = Pattern.compile(
            "\\.throw_new\\(\\s*([A-Z][A-Z0-9_]*)\\s*,");

    /** {@code const NAME: &JNIStr = jni_str!(class);}. */
    private static final Pattern CLASS_CONST = Pattern.compile(
            "const\\s+([A-Z][A-Z0-9_]*)\\s*:\\s*&JNIStr\\s*=\\s*(?:jni::)?jni_str!\\(\\s*\"([^\"]+)\"\\s*\\)");

    /** Any JNI class-name literal ({@code jni_str!("java/io/InputStream")}). */
    private static final Pattern CLASS_LITERAL = Pattern.compile(
            "jni_str!\\(\\s*\"([A-Za-z_$][\\w$]*(?:/[A-Za-z_$][\\w$]*)+)\"\\s*\\)");

    // ── Rust sources ────────────────────────────────────────────────────

    /**
     * A Rust test-only source by file name: {@code *_tests.rs}, {@code tests.rs}, or a
     * {@code tests_<topic>.rs} sidecar (AGENTS.md: a sidecar module next to the module it tests).
     */
    private static final Pattern TEST_SOURCE_NAME = Pattern.compile("(?:.*_tests|tests(?:_.*)?)\\.rs");

    static boolean isTestSourceName(String fileName) {
        return TEST_SOURCE_NAME.matcher(fileName).matches();
    }

    /** Non-test sources of {@code crates/vespera_jni/src}, line comments stripped. */
    private static Map<Path, String> rustSources() throws IOException {
        assertTrue(Files.isDirectory(JNI_SOURCES), "missing " + JNI_SOURCES.toAbsolutePath());
        Map<Path, String> sources = new TreeMap<>();
        try (Stream<Path> files = Files.walk(JNI_SOURCES)) {
            for (Path file : (Iterable<Path>) files::iterator) {
                String name = file.getFileName().toString();
                if (!name.endsWith(".rs") || isTestSourceName(name)) {
                    continue;
                }
                sources.put(file, stripComments(Files.readString(file, StandardCharsets.UTF_8)));
            }
        }
        assertFalse(sources.isEmpty(), "no Rust sources under " + JNI_SOURCES);
        return sources;
    }

    /**
     * Drops the comments of a Rust source: {@code //}, {@code ///}, {@code //!} and
     * nested {@code /* ... *}{@code /} (doc examples are not code). Everything else is
     * kept verbatim, string, raw-string and char literals included, so the lookups in
     * them still match; a block comment keeps its newlines, so the line structure does.
     */
    static String stripComments(String source) {
        StringBuilder out = new StringBuilder(source.length());
        int i = 0;
        while (i < source.length()) {
            if (source.startsWith("//", i)) {
                int newline = source.indexOf('\n', i);
                i = newline < 0 ? source.length() : newline;
            } else if (source.startsWith("/*", i)) {
                int end = blockCommentEnd(source, i);
                for (int k = i; k < end; k++) {
                    if (source.charAt(k) == '\n') {
                        out.append('\n');
                    }
                }
                i = end;
            } else {
                int end = literalEnd(source, i);
                out.append(source, i, end);
                i = end;
            }
        }
        return out.toString();
    }

    /** End (exclusive) of the token that starts at {@code i}: a string, raw string or char literal, or one char. */
    private static int literalEnd(String source, int i) {
        char c = source.charAt(i);
        char next = i + 1 < source.length() ? source.charAt(i + 1) : '\0';
        boolean prefixable = !identifierBefore(source, i);
        if (c == '"') {
            return stringEnd(source, i);
        }
        if (c == 'b' && next == '"' && prefixable) {
            return stringEnd(source, i + 1);
        }
        if ((c == 'r' || (c == 'b' && next == 'r')) && prefixable) {
            int raw = rawStringEnd(source, c == 'b' ? i + 1 : i);
            if (raw > 0) {
                return raw;
            }
        }
        if (c == '\'') {
            // A char literal such as '"' or '\'' must not open a string; a lifetime ('a) is one quote.
            int close = charLiteralEnd(source, i);
            return close > 0 ? close + 1 : i + 1;
        }
        return i + 1;
    }

    /** Whether the character before {@code i} could continue an identifier (so {@code r"} is not a raw string). */
    private static boolean identifierBefore(String source, int i) {
        if (i == 0) {
            return false;
        }
        char previous = source.charAt(i - 1);
        return Character.isLetterOrDigit(previous) || previous == '_';
    }

    /** End (exclusive) of the string literal whose opening quote is at {@code open}; escapes are skipped. */
    private static int stringEnd(String source, int open) {
        int j = open + 1;
        while (j < source.length()) {
            char c = source.charAt(j);
            if (c == '\\') {
                j += 2;
            } else if (c == '"') {
                return j + 1;
            } else {
                j++;
            }
        }
        return source.length();
    }

    /**
     * End (exclusive) of the raw string whose {@code r} is at index {@code r}, or
     * {@code -1} when that {@code r} does not open one ({@code r#ident}, {@code r} as a name).
     * A raw string ends at a quote followed by the same number of {@code #} as opened it.
     */
    private static int rawStringEnd(String source, int r) {
        int j = r + 1;
        while (j < source.length() && source.charAt(j) == '#') {
            j++;
        }
        if (j >= source.length() || source.charAt(j) != '"') {
            return -1;
        }
        String close = "\"" + "#".repeat(j - r - 1);
        int end = source.indexOf(close, j + 1);
        return end < 0 ? source.length() : end + close.length();
    }

    /** End (exclusive) of the block comment at {@code open}; block comments nest in Rust. */
    private static int blockCommentEnd(String source, int open) {
        int depth = 0;
        int j = open;
        while (j < source.length()) {
            if (source.startsWith("/*", j)) {
                depth++;
                j += 2;
            } else if (source.startsWith("*/", j)) {
                depth--;
                j += 2;
                if (depth == 0) {
                    return j;
                }
            } else {
                j++;
            }
        }
        return source.length();
    }

    /**
     * Index of the quote closing the char literal that opens at {@code open}, or
     * {@code -1} when the quote starts a lifetime ({@code 'a}) instead.
     */
    private static int charLiteralEnd(String source, int open) {
        if (open + 1 < source.length() && source.charAt(open + 1) == '\\') {
            // Escapes (newline, quote, unicode-escape form): the closing quote follows the escape.
            return source.indexOf('\'', open + 3);
        }
        return open + 2 < source.length() && source.charAt(open + 2) == '\'' ? open + 2 : -1;
    }

    /** JNI class names of every {@code throw_new} site, literal or through a {@code &JNIStr} const. */
    private static List<String> thrownClasses(Map<Path, String> sources) {
        List<String> thrown = new ArrayList<>();
        matches(THROW_NEW, sources).forEach(m -> thrown.add(m[0]));
        Map<String, String> consts = new TreeMap<>();
        matches(CLASS_CONST, sources).forEach(m -> consts.put(m[0], m[1]));
        for (String[] m : matches(THROW_NEW_CONST, sources)) {
            assertTrue(consts.containsKey(m[0]), "throw_new(" + m[0] + ", ..) names no &JNIStr const");
            thrown.add(consts.get(m[0]));
        }
        return thrown;
    }

    private static List<String[]> matches(Pattern pattern, Map<Path, String> sources) {
        List<String[]> found = new ArrayList<>();
        for (String source : sources.values()) {
            Matcher m = pattern.matcher(source);
            while (m.find()) {
                String[] groups = new String[m.groupCount()];
                for (int g = 0; g < groups.length; g++) {
                    groups[g] = m.group(g + 1);
                }
                found.add(groups);
            }
        }
        return found;
    }

    // ── metadata ────────────────────────────────────────────────────────

    private static JsonNode metadata(String file) throws IOException {
        try (InputStream in = NativeImageMetadataTest.class.getClassLoader()
                .getResourceAsStream(METADATA_DIR + file)) {
            assertNotNull(in, METADATA_DIR + file + " is not on the classpath");
            return new ObjectMapper().readTree(in);
        }
    }

    private static JsonNode jniEntry(JsonNode jniConfig, String className) {
        for (JsonNode entry : jniConfig) {
            if (className.equals(entry.path("name").asText())) {
                return entry;
            }
        }
        return null;
    }

    private static boolean hasMethod(JsonNode entry, String name, List<String> parameterTypes) {
        if (entry == null) {
            return false;
        }
        // An explicit entry covers the member. The all-public flag covers it only when the
        // member really is public: a non-public target of a class that registers
        // allPublicMethods would otherwise pass, and ship unregistered.
        return hasExplicitMethod(entry, name, parameterTypes)
                || (entry.path(name.equals("<init>") ? "allPublicConstructors" : "allPublicMethods").asBoolean()
                        && isPublicMember(entry.path("name").asText(), name, parameterTypes));
    }

    /** Whether the class {@code className} has {@code name} as a public member (reflection). */
    private static boolean isPublicMember(String className, String name, List<String> parameterTypes) {
        try {
            Class<?> type = Class.forName(className, false, NativeImageMetadataTest.class.getClassLoader());
            Class<?>[] params = new Class<?>[parameterTypes.size()];
            for (int i = 0; i < params.length; i++) {
                params[i] = classNamed(parameterTypes.get(i));
            }
            if (name.equals("<init>")) {
                type.getConstructor(params);
            } else {
                type.getMethod(name, params);
            }
            return true;
        } catch (ReflectiveOperationException | LinkageError absent) {
            return false;
        }
    }

    /** A class named in config spelling ({@code byte[]}, {@code java.lang.String}). */
    private static Class<?> classNamed(String name) throws ClassNotFoundException {
        if (name.endsWith("[]")) {
            return java.lang.reflect.Array.newInstance(
                    classNamed(name.substring(0, name.length() - 2)), 0).getClass();
        }
        return switch (name) {
            case "boolean" -> boolean.class;
            case "byte" -> byte.class;
            case "char" -> char.class;
            case "short" -> short.class;
            case "int" -> int.class;
            case "long" -> long.class;
            case "float" -> float.class;
            case "double" -> double.class;
            default -> Class.forName(name, false, NativeImageMetadataTest.class.getClassLoader());
        };
    }

    private static boolean hasExplicitMethod(JsonNode entry, String name, List<String> parameterTypes) {
        if (entry == null) {
            return false;
        }
        for (JsonNode method : entry.path("methods")) {
            if (!name.equals(method.path("name").asText())) {
                continue;
            }
            List<String> declared = new ArrayList<>();
            method.path("parameterTypes").forEach(t -> declared.add(t.asText()));
            if (declared.equals(parameterTypes)) {
                return true;
            }
        }
        return false;
    }

    /** {@code java/io/InputStream} → {@code java.io.InputStream}. */
    static String binaryName(String internalName) {
        return internalName.replace('/', '.');
    }

    /** Parameter types of a JNI method descriptor, in native-image config spelling. */
    static List<String> parameterTypes(String descriptor) {
        assertEquals('(', descriptor.charAt(0), descriptor);
        List<String> types = new ArrayList<>();
        int i = 1;
        while (descriptor.charAt(i) != ')') {
            int dims = 0;
            while (descriptor.charAt(i) == '[') {
                dims++;
                i++;
            }
            String type;
            char c = descriptor.charAt(i);
            if (c == 'L') {
                int end = descriptor.indexOf(';', i);
                type = binaryName(descriptor.substring(i + 1, end));
                i = end + 1;
            } else {
                type = switch (c) {
                    case 'Z' -> "boolean";
                    case 'B' -> "byte";
                    case 'C' -> "char";
                    case 'S' -> "short";
                    case 'I' -> "int";
                    case 'J' -> "long";
                    case 'F' -> "float";
                    case 'D' -> "double";
                    default -> throw new IllegalArgumentException(descriptor);
                };
                i++;
            }
            types.add(type + "[]".repeat(dims));
        }
        return types;
    }

    // ── JNI ─────────────────────────────────────────────────────────────

    @Test
    void descriptorParsing() {
        assertEquals(List.of("byte[]", "int", "int"), parameterTypes("([BII)V"));
        assertEquals(List.of("java.lang.Object"), parameterTypes("(Ljava/lang/Object;)Z"));
        assertEquals(List.of(), parameterTypes("()V"));
        assertEquals(List.of("java.lang.String[][]", "long"), parameterTypes("([[Ljava/lang/String;J)V"));
        assertEquals("let x = \"a//b\"; \n", stripComments("let x = \"a//b\"; // c\n"));
    }

    @Test
    void testSidecarsAreNotProductionSources() {
        assertTrue(isTestSourceName("tests.rs"));
        assertTrue(isTestSourceName("jni_impl_direct_stash_tests.rs"));
        assertTrue(isTestSourceName("tests_topic.rs"));
        assertTrue(isTestSourceName("tests_jni_lookups.rs"));
        assertFalse(isTestSourceName("jni_impl.rs"));
        assertFalse(isTestSourceName("tests_helpers.txt"));
        assertFalse(isTestSourceName("latests.rs"));
    }

    @Test
    void charLiteralsDoNotOpenAStringAndLifetimesAreNotCharLiterals() {
        // '"' is a char, so the "http://x" string after it is closed where it really closes,
        // and the lookup on that line survives (the old scanner cut it at "http://).
        assertEquals(
                "let c = '\"'; let u = \"http://x\"; f(); \n",
                stripComments("let c = '\"'; let u = \"http://x\"; f(); // tail\n"));
        assertEquals("let q = '\\''; g(); \n", stripComments("let q = '\\''; g(); // tail\n"));
        assertEquals("let u = '\\u{1F600}'; \n", stripComments("let u = '\\u{1F600}'; // tail\n"));
        assertEquals("fn f<'a>(x: &'a str) { \n", stripComments("fn f<'a>(x: &'a str) { // c\n"));
    }

    @Test
    void blockCommentsAreDroppedEvenWhenTheyHideALookupOrAQuote() {
        assertEquals("a  b", stripComments("a /* x */ b"));
        // A line comment inside a block comment does not end it, and a block comment inside a string is text.
        assertEquals("f();  g();", stripComments("f(); /* // not code */ g();"));
        assertEquals("let s = \"/* kept */\";", stripComments("let s = \"/* kept */\";"));
        // Newlines inside a block comment survive, so the line structure does.
        assertEquals("a \n b", stripComments("a /* x\n y */ b"));
        // Block comments nest in Rust.
        assertEquals("x  y", stripComments("x /* a /* b */ c */ y"));
        // A quote inside a block comment does not open a string.
        assertEquals(" f();", stripComments("/* \" */ f();"));
        // A lookup that only sits in a block comment is not code; one outside it still is.
        String commented = "/* env.throw_new(jni_str!(\"java/io/Hidden\"), \"x\") */";
        assertFalse(CLASS_LITERAL.matcher(stripComments(commented)).find());
        assertTrue(CLASS_LITERAL.matcher(stripComments("/* note */ jni_str!(\"java/io/Shown\")")).find());
    }

    @Test
    void rawStringsAreLiteralsAndRawIdentifiersAreNot() {
        // Quotes and comment markers inside a raw string neither close it nor start a comment.
        assertEquals("let s = r#\"a \"// b\" /* c */\"#; \n",
                stripComments("let s = r#\"a \"// b\" /* c */\"#; // tail\n"));
        assertEquals("let b = br\"x//y\"; \n", stripComments("let b = br\"x//y\"; // z\n"));
        assertEquals("let t = r\"/*\"; \n", stripComments("let t = r\"/*\"; // z\n"));
        assertEquals("let q = b\"//\"; \n", stripComments("let q = b\"//\"; // c\n"));
        // r#ident and a name ending in r or b are not raw-string prefixes.
        assertEquals("let r#type = 1; let bar = r; \n",
                stripComments("let r#type = 1; let bar = r; // c\n"));
    }

    @Test
    void everyCachedJniMethodIsRegistered() throws IOException {
        JsonNode jni = metadata("jni-config.json");
        Map<Path, String> sources = rustSources();
        List<String[]> resolved = matches(RESOLVE, sources);
        assertFalse(resolved.isEmpty(), "found no CachedMethod::resolve(..) lookups — extraction is stale");
        // Every call site must match RESOLVE: one with another shape (a const
        // class name, `&mut env`, ...) would otherwise be skipped silently.
        int callSites = 0;
        for (String source : sources.values()) {
            callSites += occurrences(source, "CachedMethod::resolve(");
        }
        assertEquals(callSites, resolved.size(),
                "a CachedMethod::resolve(..) call site does not match the RESOLVE extraction rule");
        for (String[] lookup : resolved) {
            String type = binaryName(lookup[0]);
            assertTrue(hasMethod(jniEntry(jni, type), lookup[1], parameterTypes(lookup[2])),
                    "jni-config.json lacks " + type + "." + lookup[1] + lookup[2]);
        }
    }

    private static int occurrences(String haystack, String needle) {
        int count = 0;
        for (int at = haystack.indexOf(needle); at >= 0; at = haystack.indexOf(needle, at + 1)) {
            count++;
        }
        return count;
    }

    @Test
    void everyCheckedCallMethodFallbackIsRegistered() throws IOException {
        // The string-based `call_method` fallbacks resolve the method on the
        // receiver's runtime class; native image walks the superclass chain to
        // the registered `java.*` declaration, so (name, sig) must be
        // registered on some class.
        JsonNode jni = metadata("jni-config.json");
        List<String[]> calls = matches(CALL_METHOD, rustSources());
        assertFalse(calls.isEmpty(), "found no call_method(..) fallbacks — extraction is stale");
        for (String[] call : calls) {
            List<String> params = parameterTypes(call[1]);
            boolean registered = false;
            for (JsonNode entry : jni) {
                registered |= hasExplicitMethod(entry, call[0], params);
            }
            assertTrue(registered, "jni-config.json registers no " + call[0] + call[1]);
        }
    }

    @Test
    void everyThrownExceptionHasItsMessageConstructor() throws IOException {
        JsonNode jni = metadata("jni-config.json");
        Map<Path, String> sources = rustSources();
        Set<String> thrown = new TreeSet<>();
        thrownClasses(sources).forEach(c -> thrown.add(binaryName(c)));
        assertFalse(thrown.isEmpty(), "found no throw_new(..) — extraction is stale");
        if (sources.values().stream().anyMatch(s -> s.contains("ThrowRuntimeExAndDefault"))) {
            // `jni::errors::ThrowRuntimeExAndDefault` throws RuntimeException.
            thrown.add("java.lang.RuntimeException");
        }
        for (String type : thrown) {
            assertTrue(hasMethod(jniEntry(jni, type), "<init>", List.of("java.lang.String")),
                    "jni-config.json lacks " + type + "(String) (ThrowNew)");
        }
    }

    @Test
    void everyJniClassLiteralIsRegistered() throws IOException {
        JsonNode jni = metadata("jni-config.json");
        List<String[]> literals = matches(CLASS_LITERAL, rustSources());
        assertFalse(literals.isEmpty(), "found no jni_str!(\"pkg/Class\") literals — extraction is stale");
        for (String[] literal : literals) {
            String type = binaryName(literal[0]);
            assertNotNull(jniEntry(jni, type), "jni-config.json does not register " + type);
        }
    }

    @Test
    void everyJniLookupCallSiteIsCoveredByAnExtractionRule() throws IOException {
        Map<Path, String> sources = rustSources();
        Map<String, Integer> calls = new TreeMap<>();
        for (String source : sources.values()) {
            Matcher m = LOOKUP_CALL.matcher(source);
            while (m.find()) {
                calls.merge(m.group(1), 1, Integer::sum);
            }
        }
        // The only generic lookups are inside CachedMethod::resolve (one
        // find_class + one get_method_id, fed by the RESOLVE extraction).
        Map<String, Integer> explained = new TreeMap<>();
        explained.put("find_class", 1);
        explained.put("get_method_id", 1);
        int throwNew = thrownClasses(sources).size();
        if (throwNew > 0) {
            explained.put("throw_new", throwNew);
        }
        int callMethod = matches(CALL_METHOD, sources).size();
        if (callMethod > 0) {
            explained.put("call_method", callMethod);
        }
        assertEquals(explained, calls,
                "a JNI lookup in crates/vespera_jni is not covered by NativeImageMetadataTest: register it in "
                        + METADATA_DIR + "jni-config.json and extend the extraction rules");
    }

    @Test
    void jniCrateInternalsAreRegisteredForTheAuditedVersion() throws IOException {
        String manifest = Files.readString(JNI_SOURCES.resolveSibling("Cargo.toml"), StandardCharsets.UTF_8);
        Matcher dep = Pattern.compile("(?m)^jni\\s*=\\s*(?:\\{[^}]*version\\s*=\\s*)?\"([^\"]+)\"").matcher(manifest);
        assertTrue(dep.find(), "no `jni` dependency in crates/vespera_jni/Cargo.toml");
        assertEquals(AUDITED_JNI_CRATE, dep.group(1),
                "the jni crate changed: re-audit its internal JNI lookups (see AUDITED_JNI_CRATE)");
        JsonNode jni = metadata("jni-config.json");
        for (String type : JNI_CRATE_CLASSES) {
            JsonNode entry = jniEntry(jni, type);
            assertNotNull(entry, "jni-config.json does not register " + type);
            assertTrue(entry.path("allPublicMethods").asBoolean()
                            && entry.path("allPublicConstructors").asBoolean(),
                    type + " must register allPublicMethods + allPublicConstructors (jni crate bindings)");
        }
        for (String array : JNI_CRATE_ARRAY_CLASSES) {
            assertNotNull(jniEntry(jni, array), "jni-config.json does not register " + array);
        }
    }

    // ── resources / reflection ──────────────────────────────────────────

    @Test
    void bundledNativeLibrariesAndVersionResourceAreIncluded() throws IOException {
        List<Pattern> includes = new ArrayList<>();
        metadata("resource-config.json").path("resources").path("includes")
                .forEach(p -> includes.add(Pattern.compile(p.path("pattern").asText())));
        assertFalse(includes.isEmpty());
        List<String> requested = new ArrayList<>();
        for (String platform : List.of("linux-x86_64", "linux-aarch64-musl", "macos-aarch64", "windows-x86_64")) {
            for (String file : List.of("libdemo.so", "libdemo.dylib", "demo.dll")) {
                VesperaNativeLoader.resolveBundledResource(List.of(platform), file, path -> {
                    requested.add(path);
                    return new ByteArrayInputStream(new byte[0]);
                });
            }
        }
        requested.add("com/devfive/vespera/bridge/vespera-bridge.properties");
        for (String path : requested) {
            assertTrue(includes.stream().anyMatch(p -> p.matcher(path).matches()),
                    "resource-config.json does not include " + path);
        }
        assertFalse(includes.stream().anyMatch(p -> p.matcher("native/linux-x86_64/x/y.so").matches()),
                "resource pattern should stay narrow");
    }

    @Test
    void virtualThreadProbeIsRegisteredForReflection() throws IOException {
        // VesperaDirectBufferPool resolves Thread#isVirtual() via a MethodHandle
        // (the bridge compiles against Java 17).
        boolean found = false;
        for (JsonNode entry : metadata("reflect-config.json")) {
            found |= "java.lang.Thread".equals(entry.path("name").asText())
                    && hasMethod(entry, "isVirtual", List.of());
        }
        assertTrue(found, "reflect-config.json lacks java.lang.Thread#isVirtual()");
    }

    /** A class whose only non-public member is {@link #poke()}; registered in the probe entry below. */
    static class Hidden {
        void poke() {
        }

        public void open() {
        }
    }

    @Test
    void theAllPublicFlagOnlyCoversPublicMembers() throws IOException {
        // The flag alone must not cover a package-private member (a future JNI lookup on one
        // would otherwise pass this check and fail only inside a native image).
        JsonNode entry = new ObjectMapper().readTree(
                "{\"name\":\"" + Hidden.class.getName() + "\",\"allPublicMethods\":true}");
        assertTrue(hasMethod(entry, "open", List.of()), "a public member of an allPublicMethods class");
        assertFalse(hasMethod(entry, "poke", List.of()),
                "a package-private member is not covered by allPublicMethods");
        assertFalse(hasMethod(entry, "missing", List.of()));
    }

    // ── Spring AOT ──────────────────────────────────────────────────────

    private static List<Class<?>> importedHints(Class<?> autoConfiguration) {
        ImportRuntimeHints imported = autoConfiguration.getAnnotation(ImportRuntimeHints.class);
        assertNotNull(imported, autoConfiguration.getSimpleName() + " imports no runtime hints");
        return List.of(imported.value());
    }

    @Test
    void servletAutoConfigurationImportsProxyAndSecurityHints() {
        List<Class<?>> imported = importedHints(VesperaBridgeAutoConfiguration.class);
        assertTrue(imported.contains(VesperaBridgeRuntimeHints.class));
        assertTrue(imported.contains(VesperaSecurityRuntimeHints.class));
    }

    @Test
    void reactiveAutoConfigurationImportsOnlyTheServletFreeSecurityHints() {
        // VesperaBridgeRuntimeHints references the servlet-only proxy method.
        assertEquals(List.of(VesperaSecurityRuntimeHints.class),
                importedHints(VesperaBridgeReactiveAutoConfiguration.class));
    }

    /** What ServletByteBufferWrite and ServletByteBufferRead ask of the class of the container's stream. */
    @Test
    void servletHintsNameTheStreamsOfTheContainer() {
        assertEquals(ServletByteBufferWrite.available(), ServletByteBufferRead.available());
        List<String> tomcat = List.of("org.apache.catalina.connector.CoyoteOutputStream",
                "org.apache.catalina.connector.CoyoteInputStream");
        RuntimeHints hints = new RuntimeHints();
        new VesperaBridgeRuntimeHints().registerHints(hints, getClass().getClassLoader());
        if (ServletByteBufferWrite.available()) {
            assertInvokable(hints, tomcat.get(0), "write");
            assertInvokable(hints, tomcat.get(1), "read");
            // Another container: nothing is registered that is not there.
            assertNull(hints.reflection().getTypeHint(TypeReference.of("org.eclipse.jetty.ee11.servlet.HttpOutput")));
        } else {
            // Servlet 6.0 (Spring Boot 3) has no such method: the streams are never asked.
            tomcat.forEach(type -> assertNull(hints.reflection().getTypeHint(TypeReference.of(type))));
        }
    }

    @Test
    void springdocAutoConfigurationImportsTheDocsControllerHints() {
        assertEquals(List.of(VesperaSpringdocRuntimeHints.class),
                importedHints(VesperaSpringdocAutoConfiguration.class));
    }

    @Test
    void springdocHintsCoverTheReflectivelyMappedDocsMethod() {
        RuntimeHints hints = new RuntimeHints();
        new VesperaSpringdocRuntimeHints().registerHints(hints, getClass().getClassLoader());
        // VesperaOpenApiDocsMapping registers it via getMethod("openApi", String.class).
        assertInvokable(hints, VesperaOpenApiDocsController.class.getName(), "openApi");
        // Merge mode: SwaggerJson31's method handles, for whichever Jackson line is present.
        assertInvokable(hints, SwaggerJson31.JSON31, "mapper");
        assertInvokable(hints, SwaggerJson31.JSON30, "mapper");

        RuntimeHints both = new RuntimeHints();
        VesperaSpringdocRuntimeHints.registerMergerHints(both, type -> true);
        for (String mapper : SwaggerJson31.MAPPER_TYPES) {
            assertInvokable(both, mapper, "readValue");
            assertInvokable(both, mapper, "writeValueAsString");
            // SwaggerJson31 reads UTF-8 bytes: readValue(byte[], Class), not the String overload.
            assertEquals(List.of(List.of(TypeReference.of(byte[].class), TypeReference.of(Class.class))),
                    both.reflection().getTypeHint(TypeReference.of(mapper)).methods()
                            .filter(m -> m.getName().equals("readValue"))
                            .map(ExecutableHint::getParameterTypes).toList());
        }
        RuntimeHints none = new RuntimeHints();
        VesperaSpringdocRuntimeHints.registerMergerHints(none, type -> false);
        assertEquals(0, none.reflection().typeHints().count());
    }

    @Test
    void runtimeHintsCoverProxyMethodLookup() {
        RuntimeHints hints = new RuntimeHints();
        new VesperaBridgeRuntimeHints().registerHints(hints, getClass().getClassLoader());
        assertInvokable(hints, VesperaProxyController.class.getName(), "proxy");
    }

    @Test
    void securityHintsCoverSpringSecurityAuthoritiesOnlyWhenPresent() {
        RuntimeHints absent = new RuntimeHints();
        new VesperaSecurityRuntimeHints().registerHints(absent, getClass().getClassLoader());
        // Spring Security is not on this test classpath.
        assertEquals(null, absent.reflection().getTypeHint(TypeReference.of(SecurityAuthorities.AUTHENTICATION)));

        RuntimeHints present = new RuntimeHints();
        VesperaSecurityRuntimeHints.registerHints(present, type -> true);
        assertInvokable(present, SecurityAuthorities.AUTHENTICATION, "getAuthorities");
        assertInvokable(present, SecurityAuthorities.GRANTED_AUTHORITY, "getAuthority");
        // The anonymous check compares class names: no reflection on the token type.
        assertEquals(null, present.reflection().getTypeHint(TypeReference.of(SecurityAuthorities.ANONYMOUS_TOKEN)));
    }

    private static void assertInvokable(RuntimeHints hints, String type, String method) {
        TypeHint hint = hints.reflection().getTypeHint(TypeReference.of(type));
        assertNotNull(hint, "no reflection hint for " + type);
        boolean invokable = hint.methods().anyMatch(
                (ExecutableHint m) -> m.getName().equals(method) && m.getMode() == ExecutableMode.INVOKE);
        if (!invokable) {
            fail("no INVOKE hint for " + type + "#" + method);
        }
    }
}
