package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/**
 * A DIRECT overflow the full stash refuses already ran its handler: it is
 * answered with a complete {@code 500} wire flagged {@code "handler_ran":"true"}
 * (never a retryable {@code 503}), and the entry that filled the stash is still
 * redeemed. Runs {@link StashFullProbe} in a child JVM: the stash ceiling is
 * process-fixed.
 */
class DirectStashFullE2ETest {

    @Test
    void refusedOverflowAnswersHandlerRan500() throws Exception {
        String java = ProcessHandle.current().info().command().orElse("java");
        List<String> command = new ArrayList<>(List.of(
                java, "-cp", System.getProperty("java.class.path")));
        String nativeDir = System.getProperty("vespera.native.dir");
        if (nativeDir != null) {
            command.add("-Dvespera.native.dir=" + nativeDir);
        }
        command.add("-Dvespera.direct.stash.maxEntries=1");
        command.add(StashFullProbe.class.getName());
        // A file, not a pipe: reading a pipe to EOF would block until the
        // child exits, so the 60 s bound below would never apply.
        Path log = Files.createTempFile("vespera-stash-full-probe", ".log");
        try {
            Process child = new ProcessBuilder(command)
                    .redirectErrorStream(true)
                    .redirectOutput(log.toFile())
                    .start();
            boolean exited = child.waitFor(60, TimeUnit.SECONDS);
            if (!exited) {
                child.destroyForcibly().waitFor(10, TimeUnit.SECONDS);
            }
            String text = new String(Files.readAllBytes(log), StandardCharsets.UTF_8);
            assertTrue(exited, "probe JVM did not exit within 60 s:\n" + text);
            assertTrue(text.contains("RESULT true 500 true 200"), text);
        } finally {
            Files.deleteIfExists(log);
        }
    }
}
