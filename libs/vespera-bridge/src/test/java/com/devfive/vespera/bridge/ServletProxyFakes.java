package com.devfive.vespera.bridge;

import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Collection;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.NoSuchElementException;

/**
 * Servlet request / response stand-ins that allocate nothing per call (a
 * container's facades are reused per connection too), so an allocation
 * measured around {@link VesperaProxyController#proxy} is the proxy's own.
 * Any servlet method the proxy calls that is not implemented here fails with
 * its name.
 */
final class ServletProxyFakes {
    private ServletProxyFakes() {}

    /** The 12 request headers a browser sends with a same-origin API call. */
    static final String[][] BROWSER_HEADERS = {
        {"Host", "api.example.com"},
        {"Connection", "keep-alive"},
        {"sec-ch-ua", "\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""},
        {"sec-ch-ua-mobile", "?0"},
        {"User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko)"
                + " Chrome/131.0.0.0 Safari/537.36"},
        {"Accept", "application/json, text/plain, */*"},
        {"sec-ch-ua-platform", "\"Windows\""},
        {"Sec-Fetch-Site", "same-origin"},
        {"Sec-Fetch-Mode", "cors"},
        {"Referer", "https://api.example.com/app/dashboard"},
        {"Accept-Encoding", "gzip, deflate, br, zstd"},
        {"Cookie", "SESSION=YzI1NmQ3ZjEtOGQ0Ny00ZTdiLWI2ZWEtM2Y3YzE4ZTk2YTQx; theme=dark; lang=ko"},
    };

    /** A 2 KiB JSON document. */
    static byte[] json2k() {
        StringBuilder sb = new StringBuilder(2048).append("{\"items\":[");
        int i = 0;
        while (sb.length() < 2000) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append("{\"id\":").append(i).append(",\"name\":\"item-").append(i).append("\",\"ok\":true}");
            i++;
        }
        sb.append("]}");
        while (sb.length() < 2048) {
            sb.insert(sb.length() - 1, ' ');
        }
        return sb.toString().getBytes(StandardCharsets.UTF_8);
    }

    /** A wire response: the header the Rust side emits ({@code headersJson} members) plus {@code body}. */
    static byte[] wire(String headersJson, byte[] body) {
        String json = "{\"v\":1,\"status\":200,\"headers\":{" + headersJson
                + "},\"metadata\":{\"version\":\"0.9.0\"}}";
        byte[] header = json.getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocate(4 + header.length + body.length);
        wire.putInt(header.length).put(header).put(body);
        return wire.array();
    }

    /**
     * A {@link DirectModeDispatcher} whose native call copies {@code canned}
     * into the pooled response buffer: everything else (header encode into the
     * pooled request buffer, overflow policy, response parse) is the real code.
     */
    static DirectModeDispatcher cannedDirect(byte[] canned) {
        VesperaDirectBufferPool.DirectDispatcher fake = (in, inLen, out) -> {
            if (out.capacity() < canned.length) {
                return -canned.length;
            }
            out.put(0, canned, 0, canned.length);
            return canned.length;
        };
        return direct(fake);
    }

    /** The DIRECT mode over {@code fake} instead of the native call. */
    static DirectModeDispatcher direct(VesperaDirectBufferPool.DirectDispatcher fake) {
        return new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return dispatch(BridgeThreadState.current(), app, method, path, query, headers, body,
                        retry, virtual);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path,
                    String query, VesperaBridge.HeaderSource headers, byte[] body, boolean retry,
                    boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, fake);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path,
                    String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                    boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, fake);
            }
        });
    }

    private static final class ArrayEnumeration implements Enumeration<String> {
        private String[] items = new String[0];
        private int next;
        private int end;

        ArrayEnumeration reset(String[] values, int from, int to) {
            items = values;
            next = from;
            end = to;
            return this;
        }

        @Override
        public boolean hasMoreElements() {
            return next < end;
        }

        @Override
        public String nextElement() {
            if (next >= end) {
                throw new NoSuchElementException();
            }
            return items[next++];
        }
    }

    private static <T> T unsupported(Class<T> type) {
        return type.cast(java.lang.reflect.Proxy.newProxyInstance(
                ServletProxyFakes.class.getClassLoader(), new Class<?>[] {type}, (proxy, method, args) -> {
                    throw new UnsupportedOperationException(type.getSimpleName() + "." + method.getName());
                }));
    }

    /** A request body stream over a fixed array, rewound per request. */
    static final class BodyStream extends ServletInputStream {
        private final byte[] body;
        private int position;

        BodyStream(byte[] body) {
            this.body = body;
        }

        void rewind() {
            position = 0;
        }

        @Override
        public int read() {
            return position < body.length ? body[position++] & 0xFF : -1;
        }

        @Override
        public int read(byte[] target, int off, int len) {
            if (position >= body.length) {
                return -1;
            }
            int n = Math.min(len, body.length - position);
            System.arraycopy(body, position, target, off, n);
            position += n;
            return n;
        }

        @Override
        public boolean isFinished() {
            return position >= body.length;
        }

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setReadListener(ReadListener listener) {
        }
    }

    /** A request whose lookups allocate nothing. */
    static final class Request extends HttpServletRequestWrapper {
        private final String method;
        private final String path;
        private final String[] names;
        /** Name (as sent, lower-case and Capitalised) to its single value. */
        private final Map<String, String[]> values = new HashMap<>();
        private final ArrayEnumeration nameEnum = new ArrayEnumeration();
        private final ArrayEnumeration valueEnum = new ArrayEnumeration();
        private final ArrayEnumeration empty = new ArrayEnumeration();
        private final BodyStream body;
        private final long contentLength;
        private final String contentType;
        /** Set together for a servlet mapped below a context path ({@code /shop} + {@code /api/v1/*}). */
        private String contextPath = "";
        private String servletPath;
        private String pathInfo;
        private jakarta.servlet.http.HttpServletMapping mapping;

        Request(String method, String path, String[][] headers, String contentType, byte[] body) {
            super(unsupported(HttpServletRequest.class));
            this.method = method;
            this.path = path;
            this.contentType = contentType;
            this.body = new BodyStream(body == null ? new byte[0] : body);
            this.contentLength = body == null ? -1 : body.length;
            int extra = body == null ? 0 : 2;
            names = new String[headers.length + extra];
            for (int i = 0; i < headers.length; i++) {
                put(i, headers[i][0], headers[i][1]);
            }
            if (body != null) {
                put(headers.length, "Content-Type", contentType);
                put(headers.length + 1, "Content-Length", Integer.toString(body.length));
            }
        }

        private void put(int index, String name, String value) {
            names[index] = name;
            String[] single = {value};
            values.put(name, single);
            values.put(name.toLowerCase(Locale.ROOT), single);
            StringBuilder capitalised = new StringBuilder(name.toLowerCase(Locale.ROOT));
            for (int i = 0; i < capitalised.length(); i++) {
                if (i == 0 || capitalised.charAt(i - 1) == '-') {
                    capitalised.setCharAt(i, Character.toUpperCase(capitalised.charAt(i)));
                }
            }
            values.put(capitalised.toString(), single);
        }

        /** The same request to a prefix-mapped servlet of an application with a context path. */
        Request below(String context, String servlet) {
            contextPath = context;
            servletPath = servlet;
            pathInfo = path.substring(context.length() + servlet.length());
            mapping = new jakarta.servlet.http.HttpServletMapping() {
                @Override public String getMatchValue() { return pathInfo; }
                @Override public String getPattern() { return servlet + "/*"; }
                @Override public String getServletName() { return "dispatcherServlet"; }
                @Override public jakarta.servlet.http.MappingMatch getMappingMatch() {
                    return jakarta.servlet.http.MappingMatch.PATH;
                }
            };
            return this;
        }

        /** Make the body readable again for the next request. */
        Request rewind() {
            body.rewind();
            return this;
        }

        @Override public String getMethod() { return method; }
        @Override public String getRequestURI() { return path; }
        @Override public String getContextPath() { return contextPath; }
        @Override public String getServletPath() { return servletPath == null ? path : servletPath; }
        @Override public String getPathInfo() { return pathInfo; }
        @Override public jakarta.servlet.http.HttpServletMapping getHttpServletMapping() { return mapping; }
        @Override public String getQueryString() { return null; }
        @Override public String getProtocol() { return "HTTP/1.1"; }
        @Override public long getContentLengthLong() { return contentLength; }
        @Override public int getContentLength() { return (int) contentLength; }
        @Override public String getContentType() { return contentType; }
        @Override public String getCharacterEncoding() { return null; }
        @Override public ServletInputStream getInputStream() { return body; }
        @Override public Object getAttribute(String name) { return null; }
        @Override public void setAttribute(String name, Object value) { }
        @Override public void removeAttribute(String name) { }
        @Override public java.security.Principal getUserPrincipal() { return null; }
        @Override public String getRemoteAddr() { return "203.0.113.7"; }
        @Override public int getRemotePort() { return 51234; }
        @Override public String getScheme() { return "https"; }
        @Override public boolean isSecure() { return true; }
        @Override public boolean isAsyncStarted() { return false; }

        @Override
        public Enumeration<String> getHeaderNames() {
            return nameEnum.reset(names, 0, names.length);
        }

        @Override
        public Enumeration<String> getHeaders(String name) {
            String[] found = values.get(name);
            return found == null ? empty.reset(names, 0, 0) : valueEnum.reset(found, 0, 1);
        }

        @Override
        public String getHeader(String name) {
            String[] found = values.get(name);
            return found == null ? null : found[0];
        }
    }

    /** A response stream that only counts; {@code write(ByteBuffer)} is the Servlet 6.1 override. */
    static final class CountingStream extends ServletOutputStream {
        long bytes;
        long byteBufferWrites;

        @Override public boolean isReady() { return true; }
        @Override public void setWriteListener(WriteListener listener) { }
        @Override public void write(int b) { bytes++; }
        @Override public void write(byte[] b, int off, int len) { bytes += len; }

        public void write(ByteBuffer buffer) {
            byteBufferWrites++;
            bytes += buffer.remaining();
            buffer.position(buffer.limit());
        }
    }

    /** A response that keeps the status and counts headers. */
    static final class Response extends HttpServletResponseWrapper {
        final CountingStream out = new CountingStream();
        int status = 200;
        int headers;

        Response() {
            super(unsupported(HttpServletResponse.class));
        }

        Response recycle() {
            status = 200;
            headers = 0;
            return this;
        }

        @Override public void setStatus(int sc) { status = sc; }
        @Override public int getStatus() { return status; }
        @Override public void addHeader(String name, String value) { headers++; }
        @Override public void setHeader(String name, String value) { headers++; }
        @Override public boolean containsHeader(String name) { return false; }
        @Override public String getHeader(String name) { return null; }
        @Override public Collection<String> getHeaders(String name) { return Collections.emptyList(); }
        @Override public Collection<String> getHeaderNames() { return Collections.emptyList(); }
        @Override public void setContentLengthLong(long len) { }
        @Override public void setContentLength(int len) { }
        @Override public void setContentType(String type) { }
        @Override public ServletOutputStream getOutputStream() { return out; }
        @Override public boolean isCommitted() { return false; }
        @Override public void reset() { recycle(); }
        @Override public void resetBuffer() { }
        @Override public void flushBuffer() { }
    }
}
