package com.devfive.vespera.bridge;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * A raw HTTP/1.x client connection for the servlet proxy tests: it sends the
 * bytes it is given and parses exactly one response at a time, strictly. A
 * response that is framed wrongly (two lengths, a length on a {@code 204}, a
 * body behind a {@code HEAD}, a short chunk) fails at once, or leaves bytes
 * behind that make the next response on the connection unreadable.
 */
final class RawHttpConnection implements AutoCloseable {

    /** One parsed response. {@code framing}: {@code none}, {@code length=N}, {@code chunked}, {@code cut} or {@code close}. */
    record Response(String version, int status, String reason, List<String[]> headers, byte[] body,
            String framing, int interim) {

        List<String> values(String name) {
            return headers.stream().filter(h -> h[0].equalsIgnoreCase(name)).map(h -> h[1]).toList();
        }

        String header(String name) {
            List<String> values = values(name);
            return values.isEmpty() ? null : String.join(" || ", values);
        }

        String text() {
            return new String(body, StandardCharsets.UTF_8);
        }

        /** Whether the server announced that it closes the connection behind this response. */
        boolean closes() {
            boolean close = false;
            boolean keepAlive = false;
            for (String value : values("connection")) {
                close |= value.toLowerCase(java.util.Locale.ROOT).contains("close");
                keepAlive |= value.toLowerCase(java.util.Locale.ROOT).contains("keep-alive");
            }
            return close || cut() || framing.equals("close") || version.equals("HTTP/1.0") && !keepAlive;
        }

        /** Whether the connection ended inside the chunked body: how a server reports a late failure. */
        boolean cut() {
            return framing.equals("cut");
        }

        String describe() {
            StringBuilder out = new StringBuilder(version).append(' ').append(status).append(' ').append(reason)
                    .append(" [").append(framing).append("] ");
            headers.forEach(h -> out.append(h[0]).append(": ").append(h[1]).append(" | "));
            return out.append("body=").append(body.length).toString();
        }
    }

    final Socket socket;
    /** The server closed this connection (seen by {@link #atEnd()} or as a cut body). */
    boolean ended;
    private final OutputStream out;
    private final InputStream in;

    RawHttpConnection(int port) throws IOException {
        socket = new Socket("127.0.0.1", port);
        socket.setTcpNoDelay(true);
        socket.setSoTimeout(20_000);
        out = socket.getOutputStream();
        in = new BufferedInputStream(socket.getInputStream(), 64 * 1024);
    }

    /** {@code ip:port} the server sees for this connection. */
    String localAddress() {
        return "127.0.0.1:" + socket.getLocalPort();
    }

    void send(byte[] request) throws IOException {
        out.write(request);
        out.flush();
    }

    /** Send {@code request} and read its response; a large request is written beside the read (no deadlock). */
    Response exchange(byte[] request, boolean head) throws IOException {
        if (request.length <= 32 * 1024) {
            send(request);
            return read(head);
        }
        Thread writer = new Thread(() -> {
            try {
                send(request);
            } catch (IOException serverStoppedReading) {
                // The response says what happened.
            }
        }, "oracle-client-writer");
        writer.start();
        try {
            return read(head);
        } finally {
            try {
                writer.join(20_000);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }

    /** Whether the server closed the connection (waits for its end of stream; any byte is a failure). */
    boolean atEnd() throws IOException {
        int next = in.read();
        if (next >= 0) {
            throw new IOException("unexpected byte 0x" + Integer.toHexString(next) + " behind the response");
        }
        ended = true;
        return true;
    }

    Response read(boolean head) throws IOException {
        int interim = 0;
        while (true) {
            Response response = readOne(head);
            if (response.status() < 100 || response.status() >= 200) {
                return new Response(response.version(), response.status(), response.reason(), response.headers(),
                        response.body(), response.framing(), interim);
            }
            interim++;
        }
    }

    private Response readOne(boolean head) throws IOException {
        String line = line();
        String[] start = line.split(" ", 3);
        if (start.length < 2 || !start[0].startsWith("HTTP/1.")) {
            throw new IOException("not a status line: " + line);
        }
        int status = Integer.parseInt(start[1]);
        List<String[]> headers = new ArrayList<>();
        for (String field = line(); !field.isEmpty(); field = line()) {
            int colon = field.indexOf(':');
            if (colon <= 0) {
                throw new IOException("not a header line: " + field);
            }
            headers.add(new String[] {field.substring(0, colon), field.substring(colon + 1).strip()});
        }
        String reason = start.length > 2 ? start[2] : "";
        List<String> lengths = new ArrayList<>();
        List<String> codings = new ArrayList<>();
        for (String[] header : headers) {
            if (header[0].equalsIgnoreCase("content-length")) {
                lengths.add(header[1]);
            } else if (header[0].equalsIgnoreCase("transfer-encoding")) {
                codings.add(header[1]);
            }
        }
        if (lengths.size() > 1 || codings.size() > 1 || !lengths.isEmpty() && !codings.isEmpty()) {
            throw new IOException("ambiguous framing of " + line + ": lengths " + lengths + ", codings " + codings);
        }
        if ((status == 204 || status < 200) && (!lengths.isEmpty() || !codings.isEmpty())) {
            throw new IOException(line + " must not be framed: lengths " + lengths + ", codings " + codings);
        }
        String framing = !codings.isEmpty() ? "chunked" : !lengths.isEmpty() ? "length=" + lengths.get(0) : "none";
        if (head || status < 200 || status == 204 || status == 304) {
            return new Response(start[0], status, reason, headers, new byte[0], framing, 0);
        }
        byte[] body;
        if (!codings.isEmpty()) {
            ByteArrayOutputStream received = new ByteArrayOutputStream();
            if (!chunked(received)) {
                framing = "cut";
            }
            body = received.toByteArray();
        } else if (!lengths.isEmpty()) {
            int length = Integer.parseInt(lengths.get(0));
            body = in.readNBytes(length);
            if (body.length != length) {
                throw new EOFException("body ended after " + body.length + " of " + length + " bytes");
            }
        } else {
            framing = "close";
            body = in.readAllBytes();
        }
        return new Response(start[0], status, reason, headers, body, framing, 0);
    }

    /** Reads a chunked body into {@code body}; {@code false} when the connection ended between two chunks. */
    private boolean chunked(ByteArrayOutputStream body) throws IOException {
        while (true) {
            in.mark(1);
            if (in.read() < 0) {
                return false;
            }
            in.reset();
            int size = Integer.parseInt(line().split(";")[0].strip(), 16);
            if (size == 0) {
                while (!line().isEmpty()) {
                    // trailer
                }
                return true;
            }
            byte[] chunk = in.readNBytes(size);
            if (chunk.length != size) {
                throw new EOFException("chunk ended after " + chunk.length + " of " + size + " bytes");
            }
            body.writeBytes(chunk);
            if (!line().isEmpty()) {
                throw new IOException("chunk without its CRLF");
            }
        }
    }

    private String line() throws IOException {
        ByteArrayOutputStream line = new ByteArrayOutputStream();
        while (true) {
            int c = in.read();
            if (c < 0) {
                throw new EOFException("connection closed after \"" + line.toString(StandardCharsets.ISO_8859_1) + '"');
            }
            if (c == '\r') {
                if (in.read() != '\n') {
                    throw new IOException("CR without LF");
                }
                return line.toString(StandardCharsets.ISO_8859_1);
            }
            if (c == '\n') {
                throw new IOException("LF without CR");
            }
            line.write(c);
        }
    }

    @Override
    public void close() throws IOException {
        socket.close();
    }
}
