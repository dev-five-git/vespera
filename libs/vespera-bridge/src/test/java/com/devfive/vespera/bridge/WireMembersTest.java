package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.Random;
import org.junit.jupiter.api.Test;

/** {@link WireMembers} must be indistinguishable from the {@link LinkedHashMap} it replaces. */
class WireMembersTest {

    @Test
    void readsLikeALinkedHashMapOfAnySize() {
        Random rnd = new Random(WireJsonOracle.SEED);
        for (int i = 0; i < 3_000; i++) {
            Map<String, Object> expected = new LinkedHashMap<>();
            Map<String, Object> actual = new WireMembers();
            int names = 1 + rnd.nextInt(40);
            for (int k = rnd.nextInt(60); k > 0; k--) {
                // Few names: many of them repeat.
                String name = "x-" + rnd.nextInt(names);
                Object value = rnd.nextInt(8) == 0 ? null : rnd.nextInt(3) == 0 ? List.of("a", "b") : "v" + k;
                expected.put(name, value);
                actual = WireMembers.add(actual, name, value);
            }
            assertEquals(expected.size() > WireMembers.MAX ? LinkedHashMap.class : WireMembers.class, actual.getClass());
            assertEquals(expected, actual);
            assertEquals(actual, expected);
            assertEquals(expected.hashCode(), actual.hashCode());
            assertEquals(expected.toString(), actual.toString(), "the same order");
            assertEquals(expected.size(), actual.size());
            assertEquals(expected.isEmpty(), actual.isEmpty());
            assertEquals(new ArrayList<>(expected.keySet()), new ArrayList<>(actual.keySet()));
            assertEquals(new ArrayList<>(expected.values()), new ArrayList<>(actual.values()));
            assertEquals(new ArrayList<>(expected.entrySet()), new ArrayList<>(actual.entrySet()));
            List<Object> each = new ArrayList<>();
            expected.forEach((name, value) -> each.add(name + "=" + value));
            List<Object> eachActual = new ArrayList<>();
            actual.forEach((name, value) -> eachActual.add(name + "=" + value));
            assertEquals(each, eachActual);
            for (int k = 0; k <= names; k++) {
                String name = "x-" + k;
                assertEquals(expected.containsKey(name), actual.containsKey(name));
                assertSame(expected.get(name), actual.get(name));
                assertSame(expected.getOrDefault(name, this), actual.getOrDefault(name, this));
            }
            assertNull(actual.get(null));
            assertNull(actual.get(7));
        }
    }

    @Test
    void theIteratorEndsAndNothingCanBeChanged() {
        Map<String, Object> few = WireMembers.add(new WireMembers(), "a", "1");
        Iterator<Map.Entry<String, Object>> entries = few.entrySet().iterator();
        Map.Entry<String, Object> entry = entries.next();
        assertThrows(NoSuchElementException.class, entries::next);
        assertThrows(UnsupportedOperationException.class, () -> entry.setValue("2"));
        assertThrows(UnsupportedOperationException.class, () -> few.put("b", "2"));
        assertThrows(UnsupportedOperationException.class, () -> few.remove("a"));
        assertEquals(Map.of("a", "1"), few);
    }

    /** Headers someone keeps in a session or a cache are read back without this library's class. */
    @Test
    void isSerializedAsAJdkMap() throws Exception {
        byte[] wire = ServletProxyFakes.wire("\"content-type\":\"text/plain\",\"set-cookie\":[\"a=1\",\"b=2\"]", new byte[0]);
        Map<String, Object> headers = VesperaBridge.decodeResponse(wire).headers();
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ObjectOutputStream out = new ObjectOutputStream(bytes)) {
            out.writeObject(headers);
        }
        try (ObjectInputStream in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray())) {
            @Override
            protected Class<?> resolveClass(java.io.ObjectStreamClass type) throws java.io.IOException, ClassNotFoundException {
                if (type.getName().startsWith("com.devfive")) {
                    throw new ClassNotFoundException(type.getName());
                }
                return super.resolveClass(type);
            }
        }) {
            Object read = in.readObject();
            assertEquals(headers, read);
            assertEquals(headers.toString(), read.toString());
        }
    }
}
