package com.devfive.vespera.bridge;

import java.util.AbstractMap;
import java.util.AbstractSet;
import java.util.Arrays;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.Objects;
import java.util.Set;
import java.util.function.BiConsumer;

/**
 * The members of one decoded JSON object (the response headers, a validation
 * error) in wire order, in a single array: a {@link LinkedHashMap} has a table
 * and an entry per member. The hash of a name leads to the {@link #first}
 * member of its slot; names are compared in turn only behind one that shares
 * it. {@link WireHeaderDecoder} fills it and hands it out read-only
 * ({@link java.util.Collections#unmodifiableMap}).
 */
final class WireMembers extends AbstractMap<String, Object> implements java.io.Serializable {
    private static final long serialVersionUID = 1L;

    /** Members it holds at most; an object with more becomes a {@link LinkedHashMap} ({@link #add}). */
    static final int MAX = 16;

    /** name, value, name, value, ... */
    private Object[] pairs = new Object[8];
    private int end;
    /** 16 slots of 4 bits, by the hash of the name: the number of the first member there. */
    private long first;
    /** Bit {@code n}: slot {@code n} has a member; bit {@code 16 + n}: it has more than one. */
    private int taken;

    /**
     * {@code map} with {@code name} set to {@code value}: itself, or its
     * successor once it holds more than {@link #MAX} members. A repeated name
     * keeps its place and takes the new value, as in a {@link LinkedHashMap}.
     */
    static Map<String, Object> add(Map<String, Object> map, String name, Object value) {
        if (map instanceof WireMembers few) {
            int slot = slot(name);
            int at = few.indexOf(name, slot);
            if (at < 0 && few.end < 2 * MAX) {
                at = few.append(name, slot);
            }
            if (at >= 0) {
                few.pairs[at + 1] = value;
                return few;
            }
            map = new LinkedHashMap<>(few);
        }
        map.put(name, value);
        return map;
    }

    private int append(String name, int slot) {
        int at = end;
        if (at == pairs.length) {
            pairs = Arrays.copyOf(pairs, 2 * at);
        }
        pairs[at] = name;
        end = at + 2;
        if ((taken & 1 << slot) == 0) {
            taken |= 1 << slot;
            first |= (long) (at >> 1) << 4 * slot;
        } else {
            taken |= 1 << 16 + slot;
        }
        return at;
    }

    private static int slot(Object name) {
        int hash = Objects.hashCode(name);
        return (hash ^ hash >>> 16) & 15;
    }

    private int indexOf(Object name, int slot) {
        if ((taken & 1 << slot) == 0) {
            return -1;
        }
        Object[] p = pairs;
        int at = (int) (first >>> 4 * slot & 15) << 1;
        if (p[at].equals(name)) {
            return at;
        }
        if ((taken & 1 << 16 + slot) != 0) {
            while ((at += 2) < end) {
                if (p[at].equals(name)) {
                    return at;
                }
            }
        }
        return -1;
    }

    @Override
    public int size() {
        return end >> 1;
    }

    @Override
    public boolean containsKey(Object name) {
        return indexOf(name, slot(name)) >= 0;
    }

    @Override
    public Object get(Object name) {
        int at = indexOf(name, slot(name));
        return at < 0 ? null : pairs[at + 1];
    }

    @Override
    public void forEach(BiConsumer<? super String, ? super Object> action) {
        for (int i = 0; i < end; i += 2) {
            action.accept((String) pairs[i], pairs[i + 1]);
        }
    }

    @Override
    public Set<Map.Entry<String, Object>> entrySet() {
        return new AbstractSet<>() {
            @Override
            public int size() {
                return end >> 1;
            }

            @Override
            public Iterator<Map.Entry<String, Object>> iterator() {
                return new Iterator<>() {
                    private int next;

                    @Override
                    public boolean hasNext() {
                        return next < end;
                    }

                    @Override
                    public Map.Entry<String, Object> next() {
                        int at = next;
                        if (at >= end) {
                            throw new NoSuchElementException();
                        }
                        next = at + 2;
                        return new SimpleImmutableEntry<>((String) pairs[at], pairs[at + 1]);
                    }
                };
            }
        };
    }

    /** Serialized as the JDK map it stands in for. */
    private Object writeReplace() {
        return new LinkedHashMap<>(this);
    }
}
