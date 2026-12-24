package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import com.devfive.vespera.bridge.ServletProxyCorpus.Case;
import java.io.IOException;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.TreeMap;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;

/**
 * The fixed-seed slice of the servlet proxy oracle ({@link ServletProxyOracle}).
 * A longer run with other seeds:
 * {@code java -cp <test runtime classpath> com.devfive.vespera.bridge.ServletProxyOracleTest <cases> <seed>}.
 */
@ExtendWith(NativeConfigReset.class)
class ServletProxyOracleTest {

    /** {@code count} generated cases on two keep-alive connections; at most {@code limit} reports. */
    static List<String> sweep(ServletProxyOracle oracle, long seed, int count, boolean allModes, int limit,
            String... prefixes) throws IOException {
        List<String> reports = new ArrayList<>();
        Random random = new Random(seed);
        RawHttpConnection proxied = new RawHttpConnection(oracle.port);
        RawHttpConnection plain = new RawHttpConnection(oracle.port);
        try {
            for (int id = 1; id <= count && reports.size() < limit; id++) {
                Case c = ServletProxyCorpus.generate(random, id, allModes);
                if (prefixes.length > 0) {
                    c.prefix = ServletProxyCorpus.pick(random, prefixes);
                }
                List<String> found = oracle.run(c, proxied, plain);
                if (!found.isEmpty()) {
                    reports.add(c.describe() + "\n  " + String.join("\n  ", found));
                }
                if (!found.isEmpty() || proxied.ended || plain.ended) {
                    proxied.close();
                    plain.close();
                    proxied = new RawHttpConnection(oracle.port);
                    plain = new RawHttpConnection(oracle.port);
                }
            }
        } finally {
            proxied.close();
            plain.close();
        }
        return reports;
    }

    private static void sweep(boolean allModes) throws IOException {
        try (ServletProxyOracle oracle = new ServletProxyOracle(allModes)) {
            List<String> reports = sweep(oracle, 20261224L, 1200, allModes, 5);
            assertEquals("", String.join("\n\n", reports));
        }
    }

    private static final String[] BELOW_A_PREFIX = {
        "--server.servlet.context-path=/ctx", "--spring.mvc.servlet.path=/v1"};

    @Test
    void theBuiltInResolverAnswersLikeAPlainServlet() throws IOException {
        sweep(false);
    }

    @Test
    void everyDispatchModeAnswersLikeAPlainServlet() throws IOException {
        sweep(true);
    }

    @Test
    void belowAContextPathAndAServletPathRustGetsTheRawRemainder() throws IOException {
        try (ServletProxyOracle oracle = new ServletProxyOracle(false, BELOW_A_PREFIX)) {
            List<String> reports = sweep(oracle, 20261224L, 500, false, 5, ServletProxyCorpus.PREFIXES);
            assertEquals("", String.join("\n\n", reports));
        }
    }

    /** HTTP/2 names the host in {@code :authority}; the container lists no {@code host} header for it. */
    @Test
    void anHttp2RequestIsForwardedAndAnsweredLikeAnHttp1Request() throws Exception {
        try (ServletProxyOracle oracle = new ServletProxyOracle(false, "--server.http2.enabled=true")) {
            HttpClient client = HttpClient.newBuilder().version(HttpClient.Version.HTTP_2).build();
            String authority = "localhost:" + oracle.port;
            // The first exchange upgrades an HTTP/1.1 connection, the others are streams of it.
            for (int id = 1; id <= 5; id++) {
                Case c = new Case();
                c.id = id;
                c.method = List.of("GET", "POST", "GET", "DELETE", "HEAD").get(id - 1);
                c.body = c.method.equals("POST") ? "a body".getBytes(StandardCharsets.UTF_8) : new byte[0];
                c.status = c.method.equals("DELETE") ? 204 : 201;
                c.answer = c.status == 204 || c.head() ? new byte[0] : "answered".getBytes(StandardCharsets.UTF_8);
                c.answerHeaders.add(new String[] {"content-type", "text/plain"});
                c.answerHeaders.add(new String[] {"set-cookie", "a=1"});
                c.answerHeaders.add(new String[] {"set-cookie", "b=2"});
                oracle.cases.put(id, c);
                List<HttpResponse<String>> answers = new ArrayList<>();
                for (String side : List.of("ref", "prx")) {
                    answers.add(client.send(HttpRequest.newBuilder(URI.create("http://" + authority + "/h2?n=" + id))
                            .method(c.method, c.body.length == 0 ? HttpRequest.BodyPublishers.noBody()
                                    : HttpRequest.BodyPublishers.ofByteArray(c.body))
                            .header("x-case", Integer.toString(id)).header("x-side", side)
                            .header("Cookie", "k=v").build(), HttpResponse.BodyHandlers.ofString()));
                }
                assertEquals(HttpClient.Version.HTTP_2, answers.get(1).version());
                assertEquals(c.status, answers.get(1).statusCode(), answers.get(1).body());
                assertEquals(answers.get(0).body(), answers.get(1).body());
                assertEquals(headers(answers.get(0)), headers(answers.get(1)));
                assertEquals(1, oracle.seen.get(id).size());
                ServletProxyOracle.Seen seen = oracle.seen.get(id).get(0);
                // Without framing headers nothing tells an empty body from one a filter drained.
                assertEquals(c.method.equals("DELETE") ? DispatchMode.BIDIRECTIONAL_STREAMING : DispatchMode.DIRECT,
                        seen.via, c.method);
                assertEquals("/h2?n=" + id, seen.header.get("path").asText());
                assertEquals(authority, seen.header.get("headers").path("host").asText(), c.method + ' ' + id);
                assertEquals("k=v", seen.header.get("headers").path("cookie").asText());
                assertEquals(new String(c.body, StandardCharsets.UTF_8), new String(seen.body, StandardCharsets.UTF_8));
            }
            assertEquals(List.of(), List.copyOf(oracle.serverFindings));
        }
    }

    private static Map<String, List<String>> headers(HttpResponse<?> response) {
        Map<String, List<String>> headers = new TreeMap<>(response.headers().map());
        headers.remove("date");
        headers.computeIfPresent("x-request-id", (name, id) -> List.of("<generated>"));
        return headers;
    }

    public static void main(String[] args) throws IOException {
        int count = args.length > 0 ? Integer.parseInt(args[0]) : 20_000;
        long seed = args.length > 1 ? Long.parseLong(args[1]) : System.nanoTime();
        int limit = args.length > 2 ? Integer.parseInt(args[2]) : 20;
        for (boolean allModes : new boolean[] {false, true}) {
            long start = System.nanoTime();
            try (ServletProxyOracle oracle = new ServletProxyOracle(allModes)) {
                List<String> reports = sweep(oracle, seed, count, allModes, limit);
                System.out.println("ORACLE allModes=" + allModes + " seed=" + seed + " cases=" + count + " findings="
                        + reports.size() + " in " + (System.nanoTime() - start) / 1_000_000 + " ms");
                reports.forEach(report -> System.out.println("  - " + report));
            }
        }
        for (String prefix : ServletProxyCorpus.PREFIXES) {
            try (ServletProxyOracle oracle = new ServletProxyOracle(false, BELOW_A_PREFIX)) {
                List<String> reports = sweep(oracle, seed, count / 10, false, 3, prefix);
                System.out.println("ORACLE prefix=" + prefix + " seed=" + seed + " cases=" + count / 10 + " findings="
                        + reports.size());
                reports.forEach(report -> System.out.println("  - " + report));
            }
        }
        System.exit(0);
    }
}
