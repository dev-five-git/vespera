package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;

import org.junit.jupiter.api.Test;

class UserDirectoryNameTest {

    @Test
    void aPlainUserNameIsKeptAsIs() {
        assertEquals("svc-app_1.x", UserDirectoryName.of("svc-app_1.x"));
    }

    @Test
    void aSanitizedNameGetsADigestOfTheRawName() {
        assertEquals("DOMAIN_bob-e680180e", UserDirectoryName.of("DOMAIN\\bob"));
        assertEquals("al_ice_.._x-12df18b3", UserDirectoryName.of("al ice/..\\x"));
    }

    @Test
    void blankDotsOnlyAndAbsentNamesFallBackToUserWithADigest() {
        assertEquals("user-e3b0c442", UserDirectoryName.of(null));
        assertEquals("user-e3b0c442", UserDirectoryName.of(""));
        assertEquals("user-6c179f21", UserDirectoryName.of("  "));
        assertEquals("user-5ec1f7e7", UserDirectoryName.of(".."));
    }

    @Test
    void surroundingBlanksChangeTheNameSoTheyAreDigested() {
        assertEquals("john-7ae342d2", UserDirectoryName.of("john "));
    }

    @Test
    void namesThatSanitizeToTheSameTextStillGetDistinctDirectories() {
        assertEquals("john_smith-32ddaf65", UserDirectoryName.of("john smith"));
        assertEquals("john_smith", UserDirectoryName.of("john_smith"), "a pure name keeps its name");
        assertNotEquals(UserDirectoryName.of("john smith"), UserDirectoryName.of("john_smith"));
    }

    @Test
    void differentNonAsciiNamesGetDistinctDirectories() {
        assertEquals("__-1eb7da6d", UserDirectoryName.of("한국"));
        assertEquals("__-e6e77b83", UserDirectoryName.of("이상"));
    }
}
