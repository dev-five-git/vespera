'use client'

import { Box, Flex, Text } from '@devup-ui/react'
import { usePathname } from 'next/navigation'

const SOURCE_DIR_URL =
  'https://github.com/dev-five-git/vespera/blob/main/apps/landing/src/app/documentation'

// Maps a documentation URL to the file that renders it: `[...name]` pages are
// `<segments joined with '.'>.mdx` next to `[...name]/page.tsx`, and the
// documentation index is `page.tsx`. Brackets are percent-encoded so the
// link works on GitHub.
export function sourceUrlForPath(pathname: string) {
  const segments = pathname.split('/').filter(Boolean).slice(1)
  const file = segments.length
    ? `[...name]/${segments.join('.')}.mdx`
    : 'page.tsx'
  return encodeURI(`${SOURCE_DIR_URL}/${file}`)
}

export function Edit() {
  const pathname = usePathname()
  return (
    <Flex
      alignItems="center"
      as="a"
      borderRadius="$spacingSpacing08"
      cursor="pointer"
      data-group
      gap="$spacingSpacing08"
      href={sourceUrlForPath(pathname)}
      py="$spacingSpacing08"
      rel="noopener noreferrer"
      target="_blank"
      textDecoration="none"
    >
      <Text
        _groupHover={{
          color: '$textSub',
        }}
        color="$caption"
        typography="tiny"
      >
        Edit this page
      </Text>
      <Box
        _groupHover={{
          bg: '$textSub',
        }}
        aspectRatio="1"
        bg="$caption"
        boxSize="16px"
        maskImage="url(/icons/arrow-up-right.svg)"
        maskPos="center"
        maskRepeat="no-repeat"
        maskSize="contain"
      />
    </Flex>
  )
}
