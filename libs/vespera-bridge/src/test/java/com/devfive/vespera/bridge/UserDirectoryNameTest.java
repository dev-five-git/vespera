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
    void aPristineNameLookingDigestSuffixedIsDigestedSoItCannotCollideWithAChangedName() {
        // "john smith" is digested to "john_smith-32ddaf65"; the pristine name must not take that spot.
        assertEquals("john_smith-32ddaf65-88169ab5", UserDirectoryName.of("john_smith-32ddaf65"));
        assertNotEquals(UserDirectoryName.of("john smith"), UserDirectoryName.of("john_smith-32ddaf65"));
        // The blank fallback is "user-" + the digest of "" (e3b0c442); a pristine name with that suffix must differ.
        assertNotEquals(UserDirectoryName.of(""), UserDirectoryName.of("user-e3b0c442"));
        assertEquals("svc-app_1.x", UserDirectoryName.of("svc-app_1.x"), "a plain name without the suffix stays");
    }

    @Test
    void differentNonAsciiNamesGetDistinctDirectories() {
        assertEquals("__-1eb7da6d", UserDirectoryName.of("한국"));
        assertEquals("__-e6e77b83", UserDirectoryName.of("이상"));
    }
}
