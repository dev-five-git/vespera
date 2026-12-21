package kr.go.demo;

import com.devfive.vespera.bridge.VesperaBridge;
import org.junit.jupiter.api.Test;

import java.io.BufferedReader;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.FileInputStream;
import java.io.InputStreamReader;
import java.io.RandomAccessFile;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

/**
 * The per-thread streaming arrays of {@code crates/vespera_jni/src/jni_impl_streaming_buffer.rs}
 * under a real garbage collector.
 *
 * <p>An array above 64 KiB is kept between dispatches only through a JNI <em>weak</em> global
 * reference, promoted to a strong one for the duration of each dispatch; the collector may clear
 * it in between, and the references of a thread that exited wait in a graveyard for the next JNI
 * entry. None of that can be exercised without a JVM, so this test runs a workload in a child JVM
 * started with {@code -Xmx64m -Xcheck:jni}:
 *
 * <ul>
 *   <li>several threads stream uploads and downloads of a few hundred KiB (256 KiB pull and push
 *       arrays: weakly held) while another thread calls {@code System.gc()} in a loop, so arrays
 *       are cleared between dispatches all the time and a dispatch has to notice it;</li>
 *   <li>short-lived threads stream once and exit, feeding the graveyard;</li>
 *   <li>every echoed body is compared byte for byte (an array reused while stale, or shared by
 *       two dispatches, corrupts it);</li>
 *   <li>the JVM logs every JNI global and weak global reference it creates and deletes
 *       ({@code -Xlog:oopstorage+ref=trace}, HotSpot) and the child counts both over the
 *       workload: a reference leaked per dispatch, per cleared array or per exited thread
 *       shows as growth, and a strongly leaked array exhausts the 64 MiB heap;</li>
 *   <li>{@code -Xcheck:jni} must report nothing (a pending exception across a JNI call, a local
 *       reference overflow, a wrong reference kind).</li>
 * </ul>
 *
 * <p>{@code -Dvespera.gcStress.iterations=N} sets the dispatches per worker thread (default
 * {@value #DEFAULT_ITERATIONS}); the reference-count bound does not depend on it.
 */
class StreamingBufferGcStressTest {

    private static final int DEFAULT_ITERATIONS = 150;

    /** Reference growth tolerated over the whole run, whatever its length. */
    private static final int REFERENCE_SLACK = 48;

    /** HotSpot's log of JNI reference creation and deletion, in the child's directory. */
    private static final String REFERENCE_LOG = "jni-references.log";

    private static final Pattern REFERENCE_EVENT =
            Pattern.compile("^JNI (Global|Weak): (allocated|releasing) ");

    private static final Pattern RESULT =
            Pattern.compile("GC-STRESS OK dispatches=(\\d+) refs=(\\S+) global=(-?\\d+) weak=(-?\\d+)");

    @Test
    void largeStreamsSurviveGcPressureWithoutJniWarningsOrReferenceGrowth() throws Exception {
        String iterations = System.getProperty("vespera.gcStress.iterations",
                Integer.toString(DEFAULT_ITERATIONS));
        // The classpath goes through an argument file: it is far longer than a Windows
        // command line may be.
        Path directory = Files.createTempDirectory("vespera-gc-stress");
        Path arguments = directory.resolve("java.args");
        try {
            Files.writeString(arguments, "-cp \""
                    + System.getProperty("java.class.path").replace("\\", "\\\\") + "\"\n");
            List<String> command = new ArrayList<>(List.of(
                    Path.of(System.getProperty("java.home"), "bin", "java").toString(),
                    "-Xmx64m", "-Xcheck:jni",
                    // A relative file: a Windows drive colon would end the option. No
                    // rotation: the child counts by offsets into this one file.
                    "-Xlog:oopstorage+ref=trace:file=" + REFERENCE_LOG + ":none:filecount=0"));
            for (String key : List.of("vespera.native.dir", "vespera.streaming.chunkBytes")) {
                String value = System.getProperty(key);
                if (value != null) {
                    command.add("-D" + key + "=" + value);
                }
            }
            command.addAll(List.of("@" + arguments, Child.class.getName(), iterations));
            Process child = new ProcessBuilder(command)
                    .directory(directory.toFile())
                    .redirectErrorStream(true)
                    .start();
            child.getOutputStream().close();
            String output = new String(child.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
            assertTrue(child.waitFor(10, TimeUnit.MINUTES), "the child JVM did not exit");
            System.out.print(output);

            assertEquals(0, child.exitValue(), "child JVM failed:\n" + output);
            assertEquals(List.of(), checkJniReports(output),
                    "-Xcheck:jni reported a JNI misuse outside the JDK:\n" + output);
            assertFalse(output.contains("FATAL ERROR in native method"), output);
            Matcher result = RESULT.matcher(output);
            assertTrue(result.find(), "no result line:\n" + output);
            boolean hotspot = System.getProperty("java.vm.name", "").matches(".*(HotSpot|OpenJDK).*");
            assertTrue(!hotspot || result.group(2).equals("counted"),
                    "HotSpot logged no JNI references:\n" + output);
            if (result.group(2).equals("counted")) {
                long globalGrowth = Long.parseLong(result.group(3));
                long weakGrowth = Long.parseLong(result.group(4));
                assertTrue(globalGrowth <= REFERENCE_SLACK,
                        "JNI global references grew by " + globalGrowth + ":\n" + output);
                assertTrue(weakGrowth <= REFERENCE_SLACK,
                        "JNI weak global references grew by " + weakGrowth + ":\n" + output);
            }
        } finally {
            Files.deleteIfExists(arguments);
            Files.deleteIfExists(directory.resolve(REFERENCE_LOG));
            Files.deleteIfExists(directory);
        }
    }

    /**
     * The {@code -Xcheck:jni} reports of {@code output} that are not the JDK's own: each report
     * is a {@code WARNING} line followed by the Java stack of the thread, whose first frame is
     * the native method that made the JNI call. A report whose first frame is a JDK native is
     * the JDK's business; one from a bridge native, or from a thread without Java frames (a
     * runtime thread calling back into Java), is ours.
     */
    static List<String> checkJniReports(String output) {
        List<String> reports = new ArrayList<>();
        String[] lines = output.split("\\R");
        for (int i = 0; i < lines.length; i++) {
            if (!lines[i].startsWith("WARNING in native method") && !lines[i].startsWith("WARNING: JNI local refs")) {
                continue;
            }
            String frame = i + 1 < lines.length ? lines[i + 1].trim() : "";
            if (!frame.matches("at (java|jdk|sun)\\..*")) {
                reports.add(lines[i] + " / " + frame);
            }
        }
        return reports;
    }

    @Test
    void onlyReportsOutsideTheJdkCount() {
        String output = String.join("\n",
                "WARNING in native method: JNI call made without checking exceptions when required to from CallObjectMethod",
                "\tat java.lang.ProcessImpl.create(java.base/Native Method)",
                "WARNING: JNI local refs: 33, exceeds capacity: 32",
                "\tat com.devfive.vespera.bridge.VesperaBridge.dispatchFullStreaming(Native Method)",
                "GC-STRESS OK",
                "WARNING in native method: JNI call made with exception pending");
        assertEquals(List.of(
                        "WARNING: JNI local refs: 33, exceeds capacity: 32"
                                + " / at com.devfive.vespera.bridge.VesperaBridge.dispatchFullStreaming(Native Method)",
                        "WARNING in native method: JNI call made with exception pending / "),
                checkJniReports(output));
    }

    /** The workload, run in a JVM of its own. */
    static final class Child {

        private static final int WORKERS = 4;
        private static final Map<String, String> ECHO_HEADERS =
                Map.of("content-type", "application/octet-stream");

        private Child() {
        }

        public static void main(String[] args) throws Exception {
            int iterations = Integer.parseInt(args[0]);
            VesperaBridge.init("rust_jni_demo");
            byte[] echo = VesperaBridge.encodeRequestHeader("POST", "/echo/stream", null, ECHO_HEADERS);
            byte[] health = VesperaBridge.encodeRequest("GET", "/health", null, Map.of(), new byte[0]);

            // Warm up on this thread: method caches resolved, its own slots installed.
            Random warm = new Random(1);
            for (int i = 0; i < 8; i++) {
                upload(echo, warm, i);
                download(warm, i);
            }
            long before = referenceLogSize();

            AtomicBoolean running = new AtomicBoolean(true);
            Thread collector = new Thread(() -> {
                while (running.get()) {
                    System.gc();
                    sleep(1);
                }
            }, "gc-pressure");
            collector.setDaemon(true);
            collector.start();

            AtomicReference<Throwable> failure = new AtomicReference<>();
            List<Thread> workers = new ArrayList<>();
            for (int worker = 0; worker < WORKERS; worker++) {
                long seed = 0xC0FFEEL + worker;
                Thread thread = new Thread(() -> {
                    Random random = new Random(seed);
                    try {
                        for (int i = 0; i < iterations && failure.get() == null; i++) {
                            upload(echo, random, i);
                            download(random, i);
                            if (i % 16 == 0) {
                                // A thread that streams once and exits: its two cached
                                // references go to the graveyard.
                                Thread once = new Thread(() -> {
                                    try {
                                        upload(echo, new Random(seed), 0);
                                    } catch (Throwable t) {
                                        failure.compareAndSet(null, t);
                                    }
                                }, "stream-once");
                                once.start();
                                once.join();
                                // Any JNI entry releases the graveyard, a buffered one too.
                                assertStatus(VesperaBridge.dispatchBytes(health));
                            }
                        }
                    } catch (Throwable t) {
                        failure.compareAndSet(null, t);
                    }
                }, "gc-stress-" + worker);
                workers.add(thread);
                thread.start();
            }
            for (Thread thread : workers) {
                thread.join();
            }
            running.set(false);
            collector.join();
            if (failure.get() != null) {
                failure.get().printStackTrace(System.out);
                System.exit(1);
            }

            // The workers exited: their references are in the graveyard until the next
            // JNI entry. Collect what is only weakly held, then count again.
            assertStatus(VesperaBridge.dispatchBytes(health));
            for (int i = 0; i < 3; i++) {
                System.gc();
                sleep(20);
            }
            assertStatus(VesperaBridge.dispatchBytes(health));
            long[] growth = referenceGrowth(before, referenceLogSize());
            long dispatches = (long) WORKERS * iterations * 2;
            if (growth == null) {
                System.out.println("GC-STRESS OK dispatches=" + dispatches + " refs=unavailable global=0 weak=0");
            } else {
                System.out.println("GC-STRESS references created during the workload: global=" + growth[2]
                        + " weak=" + growth[3]);
                System.out.println("GC-STRESS OK dispatches=" + dispatches + " refs=counted global="
                        + growth[0] + " weak=" + growth[1]);
            }
            // Daemon runtime threads keep nothing alive; leave without waiting for them.
            System.exit(0);
        }

        /** A bidirectional echo of 65 KiB – 1 MiB: pull and push arrays above 64 KiB. */
        private static void upload(byte[] wireHeader, Random random, int iteration) throws Exception {
            byte[] payload = new byte[65 * 1024 + random.nextInt(960 * 1024)];
            random.nextBytes(payload);
            ByteArrayOutputStream sink = new ByteArrayOutputStream(payload.length);
            byte[] header = VesperaBridge.dispatchFullStreaming(
                    wireHeader, new ByteArrayInputStream(payload), sink);
            assertStatus(header);
            if (!Arrays.equals(payload, sink.toByteArray())) {
                throw new AssertionError("upload " + iteration + ": the echoed body differs ("
                        + payload.length + " B sent, " + sink.size() + " B back)");
            }
        }

        /** A header-first response stream of the request body (push array above 64 KiB). */
        private static void download(Random random, int iteration) throws Exception {
            byte[] payload = new byte[200 * 1024 + random.nextInt(300 * 1024)];
            random.nextBytes(payload);
            byte[] request = VesperaBridge.encodeRequest("POST", "/echo/stream", null, ECHO_HEADERS, payload);
            ByteArrayOutputStream sink = new ByteArrayOutputStream(payload.length);
            AtomicReference<byte[]> header = new AtomicReference<>();
            VesperaBridge.dispatchStreamingWithHeader(request, bytes -> header.set(bytes.clone()), sink);
            assertStatus(header.get());
            if (!Arrays.equals(payload, sink.toByteArray())) {
                throw new AssertionError("download " + iteration + ": the streamed body differs");
            }
        }

        private static void assertStatus(byte[] wire) {
            int status = VesperaBridge.decodeResponse(wire).status();
            if (status != 200) {
                throw new AssertionError("status " + status);
            }
        }

        private static long referenceLogSize() throws Exception {
            Path log = Path.of(REFERENCE_LOG);
            return Files.exists(log) ? Files.size(log) : 0;
        }

        /**
         * {@code {global growth, weak growth, globals created, weaks created}} over the part of
         * the reference log written between the two offsets, or null when the JVM logged none.
         */
        private static long[] referenceGrowth(long from, long to) throws Exception {
            if (to <= from) {
                return null;
            }
            long[] growth = new long[4];
            try (RandomAccessFile log = new RandomAccessFile(REFERENCE_LOG, "r")) {
                log.seek(from);
                BufferedReader lines = new BufferedReader(
                        new InputStreamReader(new FileInputStream(log.getFD()), StandardCharsets.ISO_8859_1));
                long read = from;
                for (String line = lines.readLine(); line != null && read < to; line = lines.readLine()) {
                    read += line.length() + 1;
                    Matcher event = REFERENCE_EVENT.matcher(line);
                    if (event.find()) {
                        int kind = event.group(1).equals("Global") ? 0 : 1;
                        boolean created = event.group(2).equals("allocated");
                        growth[kind] += created ? 1 : -1;
                        growth[kind + 2] += created ? 1 : 0;
                    }
                }
            }
            return growth[2] + growth[3] == 0 ? null : growth;
        }

        private static void sleep(long millis) {
            try {
                Thread.sleep(millis);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }
}
