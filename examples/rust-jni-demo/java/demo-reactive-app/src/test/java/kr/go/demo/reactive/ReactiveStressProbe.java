package kr.go.demo.reactive;

import com.devfive.vespera.bridge.DispatchObserver;
import com.devfive.vespera.bridge.VesperaBridge;
import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Queue;
import java.util.Random;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.LockSupport;
import org.springframework.boot.builder.SpringApplicationBuilder;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.Ordered;
import org.springframework.core.annotation.Order;
import org.springframework.http.HttpStatus;
import org.springframework.http.server.reactive.AbstractServerHttpRequest;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Scheduler;
import reactor.core.scheduler.Schedulers;
import reactor.netty.http.server.HttpServerRequest;

/**
 * Child-JVM probe for {@link ReactiveProxyE2ETest}: clients that ask for ready, waiting, panicking and
 * overdue handlers and leave whenever they like, a filter that gives up on requests, and in the end a
 * shutdown of the runtime under all of them, which is irreversible for the process. The argument is the
 * value of {@code vespera.bridge.reactive-poll-first}.
 *
 * <p>Prints {@code RESULT ok <requests>} when every client that stayed got the answer to its own request,
 * every request was reported once, no dispatch outlived the shutdown, and nothing but the shutdown
 * answered {@code 503}.
 */
public final class ReactiveStressProbe {

    private ReactiveStressProbe() {}

    private static final int CLIENTS = 24;
    private static final Duration DEADLINE = Duration.ofMillis(40);

    private static final AtomicLong BEGUN = new AtomicLong();
    private static final AtomicLong ENDED = new AtomicLong();
    private static final AtomicLong REPORTED = new AtomicLong();
    /** Given up by another thread, some before the proxy ever saw them. */
    private static final AtomicLong ABANDONED = new AtomicLong();
    private static final Queue<String> PROBLEMS = new ConcurrentLinkedQueue<>();
    /** Answers by status: every kind has to have occurred. */
    private static final TreeMap<Integer, Long> ANSWERS = new TreeMap<>();
    private static volatile boolean shuttingDown;
    private static volatile boolean stop;

    @Configuration(proxyBeanMethods = false)
    static class Watching {
        /** Counts what comes in and what is over. */
        @Bean
        @Order(Ordered.HIGHEST_PRECEDENCE)
        WebFilter counting() {
            return (exchange, chain) -> {
                BEGUN.incrementAndGet();
                return chain.filter(exchange).doFinally(signal -> ENDED.incrementAndGet());
            };
        }

        /**
         * Gives up on a request after {@code ?patience=<microseconds>}: on the event loop of its connection,
         * or with {@code &elsewhere} on a thread of Reactor. That one may write to the response while the
         * event loop does, whatever the handler (WebFlux has no lock for it), so its client never looks.
         */
        @Bean
        WebFilter impatient() {
            return (exchange, chain) -> {
                String patience = exchange.getRequest().getQueryParams().getFirst("patience");
                if (patience == null) {
                    return chain.filter(exchange);
                }
                boolean elsewhere = exchange.getRequest().getQueryParams().containsKey("elsewhere");
                return chain.filter(exchange).timeout(Duration.ofNanos(1_000L * Integer.parseInt(patience)),
                        Mono.defer(() -> {
                            if (elsewhere) {
                                ABANDONED.incrementAndGet();
                            }
                            if (!exchange.getResponse().setStatusCode(HttpStatus.REQUEST_TIMEOUT)) {
                                return Mono.empty();
                            }
                            exchange.getResponse().getHeaders().setContentLength(0);
                            return exchange.getResponse().setComplete();
                        }), elsewhere ? Schedulers.parallel() : eventLoop(exchange));
            };
        }

        private static Scheduler eventLoop(ServerWebExchange exchange) {
            HttpServerRequest request =
                    ((AbstractServerHttpRequest) exchange.getRequest()).getNativeRequest();
            ScheduledExecutorService[] loop = new ScheduledExecutorService[1];
            request.withConnection(connection -> loop[0] = connection.channel().eventLoop());
            return Schedulers.fromExecutorService(loop[0]);
        }

        @Bean
        DispatchObserver reporting() {
            return event -> REPORTED.incrementAndGet();
        }
    }

    public static void main(String[] args) throws Exception {
        try (ConfigurableApplicationContext app = new SpringApplicationBuilder(
                ReactiveDemoApplication.class, Watching.class).run("--server.port=0",
                "--logging.level.com.devfive.vespera.bridge=ERROR",
                "--vespera.bridge.reactive-poll-first=" + args[0],
                "--vespera.bridge.native.dispatch-timeout=" + DEADLINE.toMillis() + "ms")) {
            int port = app.getEnvironment().getRequiredProperty("local.server.port", Integer.class);
            List<Thread> clients = new ArrayList<>();
            for (int i = 0; i < CLIENTS; i++) {
                int seed = i;
                clients.add(new Thread(() -> client(port, new Random(seed)), "client-" + i));
            }
            clients.forEach(Thread::start);
            TimeUnit.SECONDS.sleep(3);
            shuttingDown = true;
            if (!VesperaBridge.shutdown(Duration.ofSeconds(5))) {
                PROBLEMS.add("the shutdown gave up on a dispatch");
            }
            TimeUnit.MILLISECONDS.sleep(300);
            stop = true;
            for (Thread client : clients) {
                client.join(30_000);
                if (client.isAlive()) {
                    PROBLEMS.add(client.getName() + " never got its answer");
                }
            }
            try (Client last = new Client(port)) {
                last.send("/health", "");
                expect("after the shutdown", last.read(), Set.of(503), null);
            }
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
            while (!allReported() && System.nanoTime() < deadline) {
                LockSupport.parkNanos(TimeUnit.MILLISECONDS.toNanos(5));
            }
            if (!allReported()) {
                PROBLEMS.add(BEGUN + " begun, " + ENDED + " ended, " + ABANDONED + " abandoned, "
                        + REPORTED + " reported");
            }
        }
        // Every race was there to be lost: ready and waiting, panicked, overdue, given up, shut down.
        if (!ANSWERS.keySet().equals(Set.of(200, 408, 500, 503, 504)) || ABANDONED.get() == 0) {
            PROBLEMS.add("not everything was tried: " + ANSWERS + ", " + ABANDONED + " abandoned");
        }
        PROBLEMS.stream().limit(20).forEach(System.out::println);
        System.out.println(PROBLEMS.isEmpty()
                ? "RESULT ok " + BEGUN + " requests, " + ABANDONED + " abandoned, " + ANSWERS : "RESULT failed");
        System.exit(0);
    }

    private static boolean allReported() {
        long begun = BEGUN.get();
        long reported = REPORTED.get();
        return ENDED.get() == begun && reported <= begun && reported >= begun - ABANDONED.get();
    }

    private record Answer(int status, String body) {}

    /** One raw keep-alive connection. */
    private static final class Client implements AutoCloseable {
        private final Socket socket;
        private final InputStream in;

        Client(int port) throws IOException {
            socket = new Socket(InetAddress.getLoopbackAddress(), port);
            socket.setTcpNoDelay(true);
            socket.setSoTimeout(20_000);
            in = new BufferedInputStream(socket.getInputStream());
        }

        void send(String path, String body) throws IOException {
            boolean post = !body.isEmpty() || path.startsWith("/echo/panic");
            String request = (post ? "POST " : "GET ") + path
                    + " HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\nContent-Type: application/json\r\n"
                    + (post ? "Content-Length: " + body.length() + "\r\n" : "") + "\r\n" + body;
            socket.getOutputStream().write(request.getBytes(StandardCharsets.US_ASCII));
        }

        Answer read() throws IOException {
            StringBuilder head = new StringBuilder();
            while (head.length() < 4 || head.indexOf("\r\n\r\n", head.length() - 4) < 0) {
                int next = in.read();
                if (next < 0) {
                    throw new EOFException("closed after \"" + head + '"');
                }
                head.append((char) next);
            }
            String fields = head.toString().toLowerCase(Locale.ROOT);
            int length = fields.indexOf("content-length:") + 15;
            int size = Integer.parseInt(fields.substring(length, fields.indexOf('\r', length)).trim());
            return new Answer(Integer.parseInt(fields.substring(9, 12)),
                    new String(in.readNBytes(size), StandardCharsets.US_ASCII));
        }

        /** With a reset instead of an end when {@code abruptly}. */
        void leave(boolean abruptly) throws IOException {
            if (abruptly) {
                socket.setSoLinger(true, 0);
            }
            close();
        }

        @Override
        public void close() throws IOException {
            socket.close();
        }
    }

    private static void client(int port, Random random) {
        long asked = 0;
        String path = "nothing";
        while (!stop) {
            try (Client connection = new Client(port)) {
                for (boolean stays = true; stays && !stop; asked++) {
                    int kind = random.nextInt(6);
                    String token = "{\"t\":\"" + Thread.currentThread().getName() + "/" + asked + "\"}";
                    path = switch (kind) {
                        case 0, 1 -> "/echo";
                        case 2 -> "/health";
                        case 3 -> "/echo/panic";
                        case 4 -> "/diag/sleep/stress/" + random.nextInt(3);
                        // Around the deadline of the dispatch.
                        default -> "/diag/sleep/stress/" + (DEADLINE.toMillis() - 5 + random.nextInt(25));
                    };
                    int givesUp = random.nextInt(8);
                    int patience = 1 + random.nextInt(kind == 5 ? 60_000 : 2_500);
                    if (givesUp <= 1) {
                        path += "?patience=" + patience + (givesUp == 0 ? "&elsewhere" : "");
                    }
                    connection.send(path, kind <= 1 ? token : "");
                    if (givesUp == 0 || random.nextInt(8) == 0) {
                        // Before, while or after it is answered.
                        LockSupport.parkNanos(random.nextInt(3) * random.nextInt(1_000 * patience));
                        connection.leave(random.nextBoolean());
                        stays = false;
                        continue;
                    }
                    Answer answer = connection.read();
                    boolean givenUp = givesUp == 1 && answer.status == 408;
                    boolean shutDown = answer.status == 503 && shuttingDown;
                    if (!givenUp && !shutDown) {
                        // A machine under load may take longer than the deadline for the short timers too.
                        expect(path, answer, kind == 3 ? Set.of(500) : kind >= 4 ? Set.of(200, 504) : Set.of(200),
                                switch (kind) {
                                    case 0, 1 -> token;
                                    case 2 -> "ok";
                                    case 3 -> null;
                                    default -> answer.status == 200 ? "slept" : null;
                                });
                    }
                    synchronized (ANSWERS) {
                        ANSWERS.merge(answer.status, 1L, Long::sum);
                    }
                }
            } catch (IOException | RuntimeException failed) {
                PROBLEMS.add(path + ": " + failed);
            }
        }
    }

    private static void expect(String path, Answer answer, Set<Integer> statuses, String body) {
        if (!statuses.contains(answer.status) || body != null && !body.equals(answer.body)) {
            PROBLEMS.add(path + ": " + answer);
        }
    }
}
