package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/**
 * The code only a GraalVM native image runs ({@link NativeImage}), run here: the bridge is loaded a second
 * time with the check for an image answered with yes, and must do what the bridge of this JVM does.
 */
class AsNativeImageTest {

    private static final String IMAGE_CODE = "org.graalvm.nativeimage.imagecode";
    /** Asked for in its place, so that nothing else in this JVM takes it for an image. As long as the other. */
    private static final String ANSWERED = "vespera.test.is-in-a-native-image";

    private static Image image;

    /** Defines every class of the bridge again, {@link NativeImage} with the name of another property. */
    private static final class Image extends ClassLoader {
        Image() {
            super(AsNativeImageTest.class.getClassLoader());
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (!name.startsWith("com.devfive.vespera.bridge.")) {
                return super.loadClass(name, resolve);
            }
            synchronized (getClassLoadingLock(name)) {
                Class<?> loaded = findLoadedClass(name);
                return loaded != null ? loaded : define(name);
            }
        }

        private Class<?> define(String name) throws ClassNotFoundException {
            try (InputStream in = getResourceAsStream(name.replace('.', '/') + ".class")) {
                if (in == null) {
                    throw new ClassNotFoundException(name);
                }
                byte[] file = in.readAllBytes();
                if (name.equals(NativeImage.class.getName())) {
                    // Every char of a class file as a char of a string and back.
                    String text = new String(file, StandardCharsets.ISO_8859_1);
                    assertTrue(text.contains(IMAGE_CODE));
                    file = text.replace(IMAGE_CODE, ANSWERED).getBytes(StandardCharsets.ISO_8859_1);
                }
                return defineClass(name, file, 0, file.length);
            } catch (IOException unreadable) {
                throw new ClassNotFoundException(name, unreadable);
            }
        }

        Object ask(Class<?> type, String method, Class<?>[] parameters, Object... arguments) throws Exception {
            Method asked = loadClass(type.getName()).getDeclaredMethod(method, parameters);
            asked.setAccessible(true);
            return asked.invoke(null, arguments);
        }
    }

    @BeforeAll
    static void load() throws Exception {
        assertEquals(IMAGE_CODE.length(), ANSWERED.length());
        System.setProperty(ANSWERED, "runtime");
        image = new Image();
        Class<?> flag = Class.forName(NativeImage.class.getName(), true, image);
        assertNotSame(NativeImage.class, flag);
        Field running = flag.getDeclaredField("RUNNING");
        running.setAccessible(true);
        assertEquals(true, running.get(null));
        assertFalse(NativeImage.RUNNING);
    }

    @AfterAll
    static void forget() {
        System.clearProperty(ANSWERED);
    }

    private static final String[] PARTS = {
        "a", "plain text, long enough for more than one word of eight", "\"", "\\", "\n", "\u0000", "\u001F", "\u007F",
        "\u0080", "\u00E9", "\u00FF", "\u0100", "\uD55C\uAE00", "\uD83D\uDE00", "\uD800", "\uDFFF",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "x".repeat(255), "y".repeat(256), "z".repeat(257),
    };

    private static List<String> texts() {
        List<String> texts = new ArrayList<>(List.of(PARTS));
        texts.add("");
        Random random = new Random(31);
        for (int i = 0; i < 2_000; i++) {
            StringBuilder text = new StringBuilder();
            for (int parts = 1 + random.nextInt(5); parts > 0; parts--) {
                text.append(PARTS[random.nextInt(PARTS.length)]);
            }
            texts.add(text.toString());
        }
        return texts;
    }

    @Test
    void aRequestIsEncodedAlike() throws Exception {
        Class<?>[] parameters = {
            String.class, String.class, String.class, String.class, Map.class, byte[].class};
        byte[] body = {1, 2, 3};
        for (String text : texts()) {
            Map<String, String> headers = new LinkedHashMap<>();
            headers.put("x-text", text);
            headers.put("accept", "*/*");
            byte[] here = VesperaWireCodec.encodeRequest(null, "GET", "/" + text.replace('?', '_'), text, headers, body);
            assertArrayEquals(here, (byte[]) image.ask(VesperaWireCodec.class, "encodeRequest", parameters,
                    null, "GET", "/" + text.replace('?', '_'), text, headers, body));
        }
    }

    @Test
    void aTextBodyIsLookedAtAlike() throws Exception {
        for (String text : texts()) {
            assertEquals(VesperaClient.allLatin1(text),
                    image.ask(VesperaClient.class, "allLatin1", new Class<?>[] {String.class}, text));
        }
    }

    @Test
    void aThreadIsKnownAlike() throws Exception {
        assertEquals(false, image.ask(VesperaDirectBufferPool.class, "currentThreadIsVirtual", new Class<?>[0]));
        Method start;
        try {
            start = Thread.class.getMethod("startVirtualThread", Runnable.class);
        } catch (NoSuchMethodException before21) {
            return;
        }
        List<Object> answers = new ArrayList<>();
        Thread virtual = (Thread) start.invoke(null, (Runnable) () -> {
            for (int i = 0; i < 2; i++) {
                try {
                    answers.add(image.ask(VesperaDirectBufferPool.class, "currentThreadIsVirtual", new Class<?>[0]));
                } catch (Exception failure) {
                    answers.add(failure);
                }
            }
        });
        virtual.join();
        assertEquals(List.of(true, true), answers);
    }
}
