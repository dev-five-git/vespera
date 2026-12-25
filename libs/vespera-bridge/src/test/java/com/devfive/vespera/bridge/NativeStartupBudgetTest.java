package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.management.BufferPoolMXBean;
import java.lang.management.ManagementFactory;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;

/**
 * What a start costs in units every machine counts alike: requests to the
 * file system, passes over the library, JDK subsystems brought up, memory left behind.
 */
class NativeStartupBudgetTest {

    private static final byte[] LIBRARY = "a native library".repeat(20_000).getBytes(StandardCharsets.UTF_8);

    /** Start like a JVM whose JAR bundles {@link #LIBRARY} and its sidecar; {@code reads} counts passes over it. */
    private static Path start(Path base, AtomicInteger reads) throws Exception {
        NativeDigestSidecar.BundledDigest sidecar = new NativeDigestSidecar.BundledDigest(
                LoaderTestSupport.sha256(LIBRARY), LIBRARY.length, LoaderTestSupport.crc32(LIBRARY));
        VesperaNativeLoader.Extracted copy = NativeCacheSweep.extractAndClaim(
                () -> VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll", base, () -> {
                    reads.incrementAndGet();
                    return new ByteArrayInputStream(LIBRARY);
                }, sidecar), System.currentTimeMillis());
        if (!copy.reusable()) {
            throw new IllegalStateException("not cached: " + copy);
        }
        NativeCacheSweep.release(copy.library().getParent()); // the next start is another JVM's
        return copy.library();
    }

    @Test
    void aStartAsksForEveryDirectoryAndFileOnce() throws Exception {
        Path root = Files.createTempDirectory("vespera-budget-").toRealPath();
        try {
            CountingFileSystem files = new CountingFileSystem();
            Path base = files.path(root).resolve("vespera-me");
            boolean posix = NativeExtractionDir.posixSupported(base);
            AtomicInteger reads = new AtomicInteger();

            Path library = start(base, reads);
            assertArrayEquals(LIBRARY, Files.readAllBytes(Path.of(library.toString())));
            assertEquals(1, reads.get(), "copied and hashed in one pass");
            assertEquals(expected(posix, base, Map.of("createDirectory", 2, "list", 1, "move", 1, "open", 3,
                    "readAttributes", 10, "setTimes", 1, "toRealPath", 1), "setPermissions"), requests(files));

            files.requests.clear();
            assertEquals(library, start(base, reads));
            assertEquals(1, reads.get(), "a verified copy is not read from the JAR again");
            // The base, the cache directory, the library before it is hashed and before it is loaded.
            assertEquals(expected(posix, base, Map.of("open", 2, "readAttributes", 4, "setTimes", 1,
                    "toRealPath", 1)), requests(files));
        } finally {
            LoaderTestSupport.deleteTree(root);
        }
    }

    /** {@code common}, with what the ownership checks of each family of systems add. */
    private static Map<String, Integer> expected(boolean posix, Path base, Map<String, Integer> common,
            String... posixOnly) {
        Map<String, Integer> expected = new TreeMap<>(common);
        if (posix) {
            expected.merge("readAttributes", base.getNameCount(), Integer::sum); // every ancestor
            for (String request : posixOnly) {
                expected.put(request, 1);
            }
        } else {
            expected.put("getAcl", 2);
            expected.put("getOwner", 2);
        }
        return expected;
    }

    /** All but the sticky bit of the ancestors others may write to: {@code /tmp}, or none. */
    private static Map<String, Integer> requests(CountingFileSystem files) {
        Map<String, Integer> requests = new TreeMap<>(files.requests);
        requests.remove("unix:mode");
        return requests;
    }

    /** Reading through an NIO channel would leave the calling thread a direct buffer it keeps until it ends. */
    @Test
    void aWarmStartLeavesItsThreadNoDirectBuffer() throws Exception {
        Path root = Files.createTempDirectory("vespera-budget-").toRealPath();
        try {
            BufferPoolMXBean direct = ManagementFactory.getPlatformMXBeans(BufferPoolMXBean.class).stream()
                    .filter(pool -> pool.getName().equals("direct")).findFirst().orElseThrow();
            Path base = root.resolve("vespera-me");
            start(base, new AtomicInteger());
            FutureTask<Long> warm = new FutureTask<>(() -> {
                long before = direct.getCount();
                start(base, new AtomicInteger());
                return direct.getCount() - before;
            });
            new Thread(warm).start(); // one that has no buffer yet
            long more = warm.get();
            assertTrue(more <= 0, more + " more (fewer: the collector freed one of another test)");
        } finally {
            LoaderTestSupport.deleteTree(root);
        }
    }

    /** Answers every request with {@code ok}, as the native side of a handler would. */
    private static final class Answering implements VesperaClient.Transport {
        @Override
        public byte[] dispatch(byte[] wireRequest) {
            byte[] header = "{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"text/plain\"}}"
                    .getBytes(StandardCharsets.UTF_8);
            return VesperaWireCodec.assembleWire(header, header.length, new byte[] {'o', 'k'});
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            return CompletableFuture.completedFuture(dispatch(wireRequest));
        }

        @Override
        public byte[] dispatchStreaming(byte[] wireRequestHeader, InputStream in, OutputStream out) {
            throw new UnsupportedOperationException();
        }
    }

    /** Child JVM: a first start, a warm one, the configuration after them, and a first request. */
    public static void main(String[] args) {
        try {
            VesperaNativeLoader.loadBundled(args[0]);
            VesperaNativeLoader.loadBundled(args[0]);
            VesperaNativeConfig.applyAfterLoad();
            String answer = new VesperaClient(new Answering(), null).post("/greet").query("n", "1")
                    .header("x-request-id", "7").json("{\"name\":\"vespera\"}").send().bodyString();
            if (!answer.equals("ok")) {
                throw new IllegalStateException(answer);
            }
            System.out.println("STARTED " + args[0]); // the trace shows this one
        } catch (UnsatisfiedLinkError refused) {
            System.out.println("REFUSED ".concat(refused.toString()));
        }
    }

    /**
     * A logger costs a start some sixty classes, and a program without Spring
     * 60 ms of its first request, and is needed only for a warning; secure
     * random numbers cost Windows some 70 ms, for the name of a file nobody else
     * can create; and each lambda or {@code +} of strings makes the JVM generate
     * classes, five milliseconds for the first and half a one for every other.
     */
    @Test
    void aStartBringsUpNoSubsystemItCanDoWithout() throws Exception {
        Path root = Files.createTempDirectory("vespera-budget-");
        try {
            // A library of the JDK's own, bundled like an application's: it loads from anywhere.
            boolean windows = File.separatorChar == '\\';
            String file = System.mapLibraryName("prefs");
            byte[] library = Files.readAllBytes(
                    Path.of(System.getProperty("java.home"), windows ? "bin" : "lib", file));
            String resource = "native/" + NativePlatformDetector.hostCandidatePlatforms(null).get(0) + "/" + file;
            Path jar = root.resolve("app.jar");
            LoaderTestSupport.writeJar(jar, Map.of(resource, library, resource + ".sha256",
                    LoaderTestSupport.pluginSidecar(library, file).getBytes(StandardCharsets.UTF_8)));
            // An argument file: the test classpath can exceed the Windows command-line limit.
            Path arguments = Files.writeString(root.resolve("java.args"), "-cp\n\"" + (jar + File.pathSeparator
                    + System.getProperty("java.class.path")).replace('\\', '/') + "\"\n");
            File output = root.resolve("child.out").toFile();
            Process child = new ProcessBuilder(Path.of(System.getProperty("java.home"), "bin", "java").toString(),
                    "@" + arguments, "-Xlog:class+load", "-Djava.io.tmpdir=" + root,
                    "-Djava.lang.invoke.MethodHandle.TRACE_METHOD_LINKAGE=true",
                    NativeStartupBudgetTest.class.getName(), "prefs")
                    .redirectErrorStream(true).redirectOutput(output).start();
            assertTrue(child.waitFor(60, TimeUnit.SECONDS), "child JVM timed out");
            List<String> log = Files.readAllLines(output.toPath(), StandardCharsets.UTF_8);
            assumeTrue(log.stream().noneMatch(line -> line.startsWith("REFUSED")), "no library to try it with");
            assertTrue(log.contains("STARTED prefs"), log.toString());
            for (String subsystem : new String[] {"java.lang.System$Logger ", "java.util.logging.LogManager ",
                    "java.security.SecureRandom ", "java.net.NetworkInterface "}) {
                assertEquals(List.of(), log.stream().filter(line -> line.contains(" " + subsystem)).toList());
            }
            assertEquals(List.of(NativeStartupBudgetTest.class.getName()), log.stream()
                    .filter(line -> line.startsWith("linkCallSite com.devfive.vespera.bridge."))
                    .map(line -> line.split(" ")[1]).distinct().toList());
        } finally {
            LoaderTestSupport.deleteTree(root);
        }
    }
}
