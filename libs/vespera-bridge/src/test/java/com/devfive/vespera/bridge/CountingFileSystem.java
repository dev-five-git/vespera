package com.devfive.vespera.bridge;

import java.io.IOException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.net.URI;
import java.nio.channels.FileChannel;
import java.nio.channels.SeekableByteChannel;
import java.nio.file.AccessMode;
import java.nio.file.CopyOption;
import java.nio.file.DirectoryStream;
import java.nio.file.FileStore;
import java.nio.file.FileSystem;
import java.nio.file.FileSystems;
import java.nio.file.LinkOption;
import java.nio.file.OpenOption;
import java.nio.file.Path;
import java.nio.file.PathMatcher;
import java.nio.file.WatchService;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileAttribute;
import java.nio.file.attribute.FileAttributeView;
import java.nio.file.attribute.UserPrincipalLookupService;
import java.nio.file.spi.FileSystemProvider;
import java.util.Map;
import java.util.Set;
import java.util.SortedMap;
import java.util.TreeMap;

/**
 * The default file system with every request for one of its {@link #path paths}
 * counted by operation: what the loader costs, the same on every machine.
 */
class CountingFileSystem extends FileSystemProvider {

    /** Requests so far, by operation. */
    final SortedMap<String, Integer> requests = new TreeMap<>();

    private final FileSystem real = FileSystems.getDefault();
    private final FileSystem counting = new CountingView();

    private void count(String operation) {
        requests.merge(operation, 1, Integer::sum);
    }

    /** A path on this file system, like every path derived from the result. */
    Path path(Path path) {
        return (Path) proxy(Counted.class, path);
    }

    /** Gives a counted path back as the default file system's own. */
    interface Counted extends Path {
        Path uncounted();
    }

    private static Path uncounted(Path path) {
        return path instanceof Counted counted ? counted.uncounted() : path;
    }

    /** {@code target}, with its requests counted and its paths counting in turn. */
    private Object proxy(Class<?> type, Object target) {
        return Proxy.newProxyInstance(getClass().getClassLoader(), new Class<?>[] {type},
                (proxy, method, args) -> switch (method.getName()) {
                    case "uncounted" -> target;
                    case "getFileSystem" -> counting;
                    case "getOwner", "getAcl", "setAcl", "setPermissions", "setTimes", "readAttributes",
                            "toRealPath" -> {
                        count(method.getName());
                        yield call(target, method, args);
                    }
                    default -> call(target, method, args);
                });
    }

    private Object call(Object target, Method method, Object[] args) throws Throwable {
        Object[] own = args == null ? null : args.clone();
        for (int i = 0; own != null && i < own.length; i++) {
            own[i] = own[i] instanceof Path path ? uncounted(path) : own[i];
        }
        try {
            Object result = method.invoke(target, own);
            return result instanceof Path path ? path(path) : result;
        } catch (InvocationTargetException failed) {
            throw failed.getCause();
        }
    }

    @Override
    public FileChannel newFileChannel(Path path, Set<? extends OpenOption> options, FileAttribute<?>... attrs)
            throws IOException {
        count("open");
        return real.provider().newFileChannel(uncounted(path), options, attrs);
    }

    @Override
    public SeekableByteChannel newByteChannel(Path path, Set<? extends OpenOption> options,
            FileAttribute<?>... attrs) throws IOException {
        count("open");
        return real.provider().newByteChannel(uncounted(path), options, attrs);
    }

    @Override
    public DirectoryStream<Path> newDirectoryStream(Path dir, DirectoryStream.Filter<? super Path> filter)
            throws IOException {
        count("list");
        return real.provider().newDirectoryStream(uncounted(dir), filter);
    }

    @Override
    public void createDirectory(Path dir, FileAttribute<?>... attrs) throws IOException {
        count("createDirectory");
        real.provider().createDirectory(uncounted(dir), attrs);
    }

    @Override
    public void delete(Path path) throws IOException {
        count("delete");
        real.provider().delete(uncounted(path));
    }

    @Override
    public void copy(Path source, Path target, CopyOption... options) throws IOException {
        count("copy");
        real.provider().copy(uncounted(source), uncounted(target), options);
    }

    @Override
    public void move(Path source, Path target, CopyOption... options) throws IOException {
        count("move");
        real.provider().move(uncounted(source), uncounted(target), options);
    }

    @Override
    public void checkAccess(Path path, AccessMode... modes) throws IOException {
        count("readAttributes");
        real.provider().checkAccess(uncounted(path), modes);
    }

    @Override
    public <A extends BasicFileAttributes> A readAttributes(Path path, Class<A> type, LinkOption... options)
            throws IOException {
        count("readAttributes");
        return real.provider().readAttributes(uncounted(path), type, options);
    }

    @Override
    public Map<String, Object> readAttributes(Path path, String attributes, LinkOption... options)
            throws IOException {
        count(attributes);
        return real.provider().readAttributes(uncounted(path), attributes, options);
    }

    @Override
    public void setAttribute(Path path, String attribute, Object value, LinkOption... options) throws IOException {
        count("setAttribute");
        real.provider().setAttribute(uncounted(path), attribute, value, options);
    }

    @Override
    public <V extends FileAttributeView> V getFileAttributeView(Path path, Class<V> type, LinkOption... options) {
        V view = real.provider().getFileAttributeView(uncounted(path), type, options);
        return view == null ? null : type.cast(proxy(type, view));
    }

    @Override
    public boolean isSameFile(Path path, Path other) throws IOException {
        count("isSameFile");
        return real.provider().isSameFile(uncounted(path), uncounted(other));
    }

    @Override
    public boolean isHidden(Path path) throws IOException {
        return real.provider().isHidden(uncounted(path));
    }

    @Override
    public FileStore getFileStore(Path path) throws IOException {
        count("getFileStore");
        return real.provider().getFileStore(uncounted(path));
    }

    @Override
    public String getScheme() {
        return "counting";
    }

    @Override
    public FileSystem newFileSystem(URI uri, Map<String, ?> env) {
        throw new UnsupportedOperationException();
    }

    @Override
    public FileSystem getFileSystem(URI uri) {
        return counting;
    }

    @Override
    public Path getPath(URI uri) {
        throw new UnsupportedOperationException();
    }

    private final class CountingView extends FileSystem {
        @Override
        public FileSystemProvider provider() {
            return CountingFileSystem.this;
        }

        @Override
        public Set<String> supportedFileAttributeViews() {
            return real.supportedFileAttributeViews();
        }

        @Override
        public Path getPath(String first, String... more) {
            return path(real.getPath(first, more));
        }

        @Override
        public UserPrincipalLookupService getUserPrincipalLookupService() {
            count("lookupPrincipal");
            return real.getUserPrincipalLookupService();
        }

        @Override
        public String getSeparator() {
            return real.getSeparator();
        }

        @Override
        public Iterable<Path> getRootDirectories() {
            return real.getRootDirectories();
        }

        @Override
        public Iterable<FileStore> getFileStores() {
            return real.getFileStores();
        }

        @Override
        public PathMatcher getPathMatcher(String syntaxAndPattern) {
            return real.getPathMatcher(syntaxAndPattern);
        }

        @Override
        public WatchService newWatchService() throws IOException {
            return real.newWatchService();
        }

        @Override
        public boolean isOpen() {
            return true;
        }

        @Override
        public boolean isReadOnly() {
            return false;
        }

        @Override
        public void close() {
            throw new UnsupportedOperationException();
        }
    }
}
