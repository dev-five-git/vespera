'use client'

import { Center, css, Grid, Text, VStack } from '@devup-ui/react'
import Link from 'next/link'
import { ComponentProps, useEffect, useLayoutEffect, useState } from 'react'

import { composeRefs } from '../compose-refs'
import { useOptionalSheetRouter } from '../sheet/router'
import { excerpt, splitByQuery } from './highlight'
import { useSearchContext } from './provider'

type Hit = {
  title: string
  text: string
  url: string
}

// Width of the desktop results panel: the `w` below is 500px as a literal
// (devup-ui extracts style values at build time), so keep the two in step.
const DESKTOP_PANEL_WIDTH = 500

// Left offset of the desktop results panel: its right border edge sits on the
// search input's right border edge (the reset sets border-box sizing, so the
// 500px width includes the panel's padding). An input that is not laid out
// (phone layout, 0-width rect) gives no anchor.
export function desktopResultLeft(refs: Iterable<HTMLElement>) {
  for (const el of refs) {
    if (el.tagName !== 'INPUT') continue
    const rect = el.getBoundingClientRect()
    if (rect.width > 0)
      return rect.left + rect.width - DESKTOP_PANEL_WIDTH + 'px'
  }
  return '50%'
}

export function Result({
  ref: refProp,
  ...props
}: Omit<ComponentProps<typeof VStack>, 'children'>) {
  const {
    debouncedValue: query,
    insideClickRefs,
    setDimmed,
  } = useSearchContext()
  const sheetRouter = useOptionalSheetRouter()

  // The anchor is measured on mount and on every resize: the input's rect is
  // 0 wide at phone width, so a value computed once would stay wrong after
  // the window is widened.
  const [desktopLeft, setDesktopLeft] = useState('50%')
  useLayoutEffect(() => {
    const measure = () =>
      setDesktopLeft(desktopResultLeft(insideClickRefs.current))
    measure()
    window.addEventListener('resize', measure)
    return () => window.removeEventListener('resize', measure)
  }, [insideClickRefs])

  // Hits are stored with the query they answer, so hits for an older query
  // are never shown for the current one.
  // A failed index load is kept apart from "no hits": an outage must not look
  // like a query that matched nothing.
  const [result, setResult] = useState<
    { query: string; hits: Hit[] } | { query: string; failed: true }
  >()
  const current = result?.query === query ? result : undefined
  const hits = current && 'hits' in current ? current.hits : undefined
  const failed = current !== undefined && 'failed' in current
  useEffect(() => {
    if (!query) return
    // A response for an older query must not overwrite the newer one.
    let active = true
    fetch('/search.json')
      .then((response) => {
        if (!response.ok) throw new Error(`search index ${response.status}`)
        return response.json() as Promise<Hit[]>
      })
      .then((data: Hit[]) => {
        if (!active) return
        setResult({
          query,
          hits: data
            .filter(Boolean)
            .filter(
              (item) =>
                item.title.toLowerCase().includes(query.toLowerCase()) ||
                item.text.toLowerCase().includes(query.toLowerCase()),
            ),
        })
      })
      .catch(() => {
        if (active) setResult({ query, failed: true })
      })
    return () => {
      active = false
    }
  }, [query])
  return (
    <Grid
      // A click inside the results must not count as an outside click
      // (provider.tsx dims / closes on document clicks outside these).
      ref={composeRefs(refProp, (el: HTMLElement | null) => {
        if (!el) return
        insideClickRefs.current.add(el)
        return () => {
          insideClickRefs.current.delete(el)
        }
      })}
      bg="$containerBackground"
      borderRadius="16px"
      h="max-content"
      left={['50%', null, null, desktopLeft]}
      pl="$spacingSpacing08"
      pos="fixed"
      pr="$spacingSpacing16"
      py="$spacingSpacing20"
      styleOrder={1}
      top={['88px', null, null, '75px']}
      transform={['translateX(-50%)', null, null, 'unset']}
      w={['calc(100% - 32px)', null, null, '500px']}
      zIndex="120"
      {...props}
    >
      <VStack
        bg="$containerBackground"
        h="max-content"
        maxH="800px"
        overflowY="auto"
        selectors={{
          '&::-webkit-scrollbar-thumb': {
            bg: '$border',
            borderRadius: '8px',
            border: '16px solid transparent',
          },
          '&::-webkit-scrollbar': {
            w: '6px',
          },
        }}
        w={[null, null, null, '468px']}
      >
        {/* It stays in the page, so that a screen reader announces each change.
            The number of results is for the screen reader only. */}
        <Center
          as="output"
          className={
            hits?.length
              ? css({
                  clipPath: 'inset(50%)',
                  h: '1px',
                  overflow: 'hidden',
                  pos: 'absolute',
                  w: '1px',
                })
              : css({ py: '40px' })
          }
        >
          <Text color="$caption" textAlign="center" typography="caption">
            {failed
              ? 'Search is unavailable.'
              : hits === undefined
                ? 'Searching...'
                : hits.length
                  ? `${hits.length} result${hits.length === 1 ? '' : 's'}`
                  : 'No search results found.'}
          </Text>
        </Center>
        {hits?.length ? (
          <VStack gap="16px">
            {hits.map((item, i) => (
              <Link
                key={item.url + i}
                href={item.url}
                onClick={() => {
                  // Following a hit closes the overlay: the root layout
                  // persists across navigation, so nothing else would.
                  setDimmed(false)
                  if (sheetRouter?.route === 'search') {
                    sheetRouter.setRoute(null)
                  }
                }}
              >
                <VStack>
                  <Text color="$title" px="16px" typography="tinyB">
                    {item.url}
                  </Text>
                  <VStack px="16px" py="12px">
                    <Text color="$title" typography="menu">
                      {item.title}
                    </Text>
                    <Text
                      color="$title"
                      display="-webkit-box"
                      overflow="hidden"
                      textOverflow="ellipsis"
                      typography="caption"
                      WebkitBoxOrient="vertical"
                      WebkitLineClamp="6"
                      whiteSpace="pre-wrap"
                    >
                      <Text>
                        {splitByQuery(excerpt(item.text, query), query).map(
                          (part, idx) =>
                            part.toLowerCase() === query.toLowerCase() ? (
                              <Text
                                key={idx}
                                color="$vesperaPrimary"
                                fontWeight="bold"
                              >
                                {part}
                              </Text>
                            ) : (
                              part
                            ),
                        )}
                      </Text>
                    </Text>
                  </VStack>
                </VStack>
              </Link>
            ))}
          </VStack>
        ) : null}
      </VStack>
    </Grid>
  )
}

export { Result as SearchResult }
