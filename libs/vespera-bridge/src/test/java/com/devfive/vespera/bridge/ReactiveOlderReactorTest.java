package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertThrows;

import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.net.URLClassLoader;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.springframework.asm.ClassReader;
import org.springframework.asm.ClassVisitor;
import org.springframework.asm.ClassWriter;
import org.springframework.asm.MethodVisitor;
import org.springframework.asm.SpringAsmInfo;
import reactor.core.publisher.Hooks;

/**
 * reactor-core tells whether its automatic context propagation is on since
 * 3.7.12; Spring Boot 3.5.0 to 3.5.6 bring an older one. The reactive proxy
 * ({@link ReactiveIsolationDriver}) must answer there as well: here in a class
 * loader whose {@link Hooks} has no such method either.
 */
class ReactiveOlderReactorTest {

    private static final String NEWER = "isAutomaticContextPropagationEnabled";

    /** The test classpath once more, with that {@link Hooks}. */
    private static final class OlderReactor extends URLClassLoader {
        OlderReactor(URL[] classpath) {
            super(classpath, ClassLoader.getPlatformClassLoader());
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            if (!name.equals(Hooks.class.getName())) {
                return super.findClass(name);
            }
            ClassWriter older = new ClassWriter(0);
            try (InputStream newer = getResourceAsStream(name.replace('.', '/') + ".class")) {
                new ClassReader(newer).accept(new ClassVisitor(SpringAsmInfo.ASM_VERSION, older) {
                    @Override
                    public MethodVisitor visitMethod(int access, String method, String descriptor, String signature,
                            String[] exceptions) {
                        return method.equals(NEWER)
                                ? null : super.visitMethod(access, method, descriptor, signature, exceptions);
                    }
                }, 0);
            } catch (IOException unreadable) {
                throw new ClassNotFoundException(name, unreadable);
            }
            byte[] bytes = older.toByteArray();
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    @Test
    void theReactiveProxyAnswers() throws Exception {
        List<URL> classpath = new ArrayList<>();
        for (String entry : System.getProperty("java.class.path").split(File.pathSeparator)) {
            if (!entry.isBlank()) {
                classpath.add(new File(entry).toURI().toURL());
            }
        }
        try (URLClassLoader isolated = new OlderReactor(classpath.toArray(URL[]::new))) {
            assertThrows(NoSuchMethodException.class,
                    () -> Class.forName(Hooks.class.getName(), true, isolated).getMethod(NEWER));
            ReactiveIsolationDriver.runIn(isolated);
        }
    }
}
