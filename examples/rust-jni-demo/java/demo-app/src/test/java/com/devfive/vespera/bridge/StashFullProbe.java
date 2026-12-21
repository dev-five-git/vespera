package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.util.Map;

/**
 * Child-JVM probe for {@link DirectStashFullE2ETest}, started with
 * {@code -Dvespera.direct.stash.maxEntries=1} (process-fixed, so not in the
 * shared test JVM): one DIRECT overflow is stashed and left unredeemed, so
 * the second overflow is refused. Its handler already ran, so the refusal is
 * a complete {@code 500} wire flagged {@code "handler_ran":"true"}, never a
 * retryable {@code 503}. Prints
 * {@code RESULT <firstOverflowed> <secondStatus> <secondHandlerRan>}, then
 * redeems the first entry ({@code <firstStatus>}).
 */
public final class StashFullProbe {

    private StashFullProbe() {}

    public static void main(String[] args) {
        VesperaBridge.init("rust_jni_demo");
        byte[] request = VesperaBridge.encodeRequest("GET", "/stream/big", null, Map.of(), null);
        ByteBuffer in = ByteBuffer.allocateDirect(request.length);
        in.put(request).flip();

        ByteBuffer first = ByteBuffer.allocateDirect(64 * 1024);
        int n = DirectStash.dispatchResumable(in, request.length, first);
        long token = n < 0 ? DirectStash.token(first) : 0L;

        ByteBuffer second = ByteBuffer.allocateDirect(64 * 1024);
        int m = DirectStash.dispatchResumable(in, request.length, second);
        int secondStatus = -1;
        String secondHandlerRan = null;
        if (m >= 0) {
            byte[] wire = new byte[m];
            second.get(0, wire);
            VesperaBridge.DecodedResponse decoded = VesperaBridge.decodeResponse(wire);
            secondStatus = decoded.status();
            secondHandlerRan = decoded.metadata().get("handler_ran");
        }

        int firstStatus = -1;
        if (token != 0L) {
            int k = n;
            ByteBuffer big = null;
            for (int cap = -n + 1024; k < 0 && k != Integer.MIN_VALUE && cap <= (64 << 20); cap *= 2) {
                big = ByteBuffer.allocateDirect(Math.max(cap, -k));
                k = DirectStash.fetch0(token, big);
            }
            if (k >= 0) {
                byte[] wire = new byte[k];
                big.get(0, wire);
                firstStatus = VesperaBridge.decodeResponse(wire).status();
            }
        }
        System.out.println("RESULT " + (token != 0L) + " " + secondStatus + " " + secondHandlerRan
                + " " + firstStatus);
        System.exit(0);
    }
}
