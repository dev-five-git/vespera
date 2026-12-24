package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.http.HttpServletMapping;
import jakarta.servlet.http.MappingMatch;
import java.util.Random;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.springframework.mock.web.MockHttpServletMapping;
import org.springframework.mock.web.MockHttpServletRequest;

/** Servlet-path / context-path / path-parameter handling of the forwarded path. */
class RequestPathsTest {

    private static MockHttpServletRequest request(
            String uri, String context, String servletPath, MappingMatch match) {
        MockHttpServletRequest request = new MockHttpServletRequest("GET", uri);
        request.setContextPath(context);
        request.setServletPath(servletPath);
        if (match != null) {
            request.setHttpServletMapping(new MockHttpServletMapping("", "", "dispatcher", match));
        }
        return request;
    }

    @ParameterizedTest
    @CsvSource({
            // uri, context, servletPath, mapping, expected
            "/v1/health, '', /v1, PATH, /health",
            "/api/v1/users/7, /api, /v1, PATH, /users/7",
            "/v1, '', /v1, PATH, /",
            "/v1x/health, '', /v1, PATH, /v1x/health",
            // the default "/" mapping reports the whole path as servlet path: untouched
            "/health, '', /health, DEFAULT, /health",
            "/users/7, '', /users/7, EXACT, /users/7",
            "/api/health, /api, /health, , /health",
            // ;path parameters are dropped from every segment
            "/files;jsessionid=ABC/a;v=1/b, '', '', DEFAULT, /files/a/b",
            "/api;x=1/health;jsessionid=Z, /api, '', DEFAULT, /health",
    })
    void forwardsTheApplicationRelativePath(
            String uri, String context, String servletPath, MappingMatch match, String expected) {
        assertEquals(expected, VesperaProxyController.pathWithinApplication(
                request(uri, context, servletPath, match)));
    }

    /**
     * The servlet path is decoded and normalised by the container, the
     * request URI is not: the prefix is stripped by matching decoded raw
     * segments, so the forwarded remainder stays raw.
     */
    @ParameterizedTest
    @CsvSource({
            // uri, servletPath, expected
            "/%61pi/users, /api, /users",
            "/%61pi/users%2Fx, /api, /users%2Fx",
            "//api/users, /api, /users",
            "/api//users, /api, //users",
            "//api//v1/users, /api/v1, /users",
            // encodedSolidusHandling=decode: one raw segment holds two decoded ones
            "/api%2Fv1/users, /api/v1, /users",
            // encodedSolidusHandling=passthrough: %2F stays part of the remainder
            "/api/%2F/users, /api, /%2F/users",
            // dot segments the container resolved
            "/api/x/../users, /api, /users",
            "/x/../api/users, /api, /users",
            "/api/./users, /api, /users",
            "/%2e%2e/api/users, /api, /users",
            "/api;v=1/users, /api, /users",
            // non-ASCII servlet path
            "/%C3%A9t%C3%A9/users, /été, /users",
    })
    void prefixStripMatchesDecodedSegments(String uri, String servletPath, String expected) {
        assertEquals(expected, RequestPaths.pathWithinApplication(
                request(uri, "", servletPath, MappingMatch.PATH)));
    }

    /**
     * A literally spelled prefix is cut off without walking the segments; that
     * must give what the walk gives for every spelling of every path.
     */
    @Test
    void theLiteralPrefixShortcutGivesWhatTheSegmentWalkGives() {
        String[] pieces = {"/v1", "/v1", "/a", "/b", "/", "/.", "/..", "/...", "/%2e", "/%2E%2e", "/%76%31", "/x%2Fv1",
            "/%2f", "/a%20b", "/c%", "/d%2", "/.well-known", "/v1x", "/v1.", "/é", "/%C3%A9", "v1", "%2e", "+"};
        Random random = new Random(20261224);
        int shortened = 0;
        for (int n = 0; n < 40_000; n++) {
            String servletPath = new String[] {"/v1", "/a/b", "/é", "/v1/a", "/%", "/v1/"}[random.nextInt(6)];
            StringBuilder path = new StringBuilder(random.nextInt(3) == 0 ? "" : servletPath);
            for (int i = random.nextInt(5); i > 0; i--) {
                path.append(pieces[random.nextInt(pieces.length)]);
            }
            String pathInfo = random.nextBoolean() ? null : "/info %";
            String expected = RequestPaths.stripServletPathBySegments(path.toString(), servletPath, pathInfo);
            assertEquals(expected, RequestPaths.stripServletPath(path.toString(), servletPath, pathInfo),
                    path + " under " + servletPath);
            shortened += expected.length() < path.length() ? 1 : 0;
        }
        assertTrue(shortened > 10_000, "the prefix was found in " + shortened + " paths");
    }

    @Test
    void unmatchablePrefixFallsBackToTheEncodedPathInfo() {
        MockHttpServletRequest request = request("/elsewhere/x", "", "/api", MappingMatch.PATH);
        request.setPathInfo("/us ers/é%");
        assertEquals("/us%20ers/%C3%A9%25", RequestPaths.pathWithinApplication(request));
    }

    @Test
    void containersWithoutMappingSupportAreTreatedAsUnmapped() {
        MockHttpServletRequest unsupported = new MockHttpServletRequest("GET", "/v1/health") {
            @Override
            public HttpServletMapping getHttpServletMapping() {
                throw new UnsupportedOperationException();
            }
        };
        unsupported.setServletPath("/v1");
        assertNull(RequestPaths.prefixMappedServletPath(unsupported));
        assertEquals("/v1/health", RequestPaths.pathWithinApplication(unsupported));

        MockHttpServletRequest noMapping = new MockHttpServletRequest("GET", "/v1/health") {
            @Override
            public HttpServletMapping getHttpServletMapping() {
                return null;
            }
        };
        assertNull(RequestPaths.prefixMappedServletPath(noMapping));
    }

    @Test
    void helpersHandleNullAndParameterFreeInput() {
        assertNull(RequestPaths.stripPathParameters(null));
        assertEquals("/plain", RequestPaths.stripPathParameters("/plain"));
        assertEquals("/a", RequestPaths.stripPrefix("/a", null));
        assertEquals("/a", RequestPaths.stripPrefix("/a", ""));
        assertEquals("/a", RequestPaths.stripPrefix("/a", "/b"));
    }
}
