'use client'

import { Center, css, Grid, Text, VStack } from '@devup-ui/react'
import Link from 'next/link'
import { ComponentProps, useEffect, useState } from 'react'

import { MarkdownParser } from '../markdown-parser'
import { splitByQuery } from './highlight'
import { useSearchContext } from './provider'

type Hit = {
  title: string
  text: string
  url: string
}

export function Result(props: Omit<ComponentProps<typeof VStack>, 'children'>) {
  const { debouncedValue: query, insideClickRefs } = useSearchContext()
  const inputRef = Array.from(insideClickRefs.current).find(
    (el) => el.tagName === 'INPUT',
  )
  const inputRect = inputRef?.getBoundingClientRect()
  const desktopLeft = inputRect
    ? inputRect.left - inputRect.width + 16 + 'px'
    : '50%'

  // Hits are stored with the query they answer, so hits for an older query
  // are never shown for the current one.
  const [result, setResult] = useState<{ query: string; hits: Hit[] }>()
  const hits = result?.query === query ? result.hits : undefined
  useEffect(() => {
    if (!query) return
    // A response for an older query must not overwrite the newer one.
    let active = true
    fetch('/search.json')
      .then((response) => response.json())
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
        if (active) setResult({ query, hits: [] })
      })
    return () => {
      active = false
    }
  }, [query])
  return (
    <Grid
      ref={(el) => {
        // A click inside the results must not count as an outside click
        // (provider.tsx dims / closes on document clicks outside these).
        if (!el) return
        insideClickRefs.current.add(el)
        return () => {
          insideClickRefs.current.delete(el)
        }
      }}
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
        {hits === undefined ? (
          <Center py="40px">
            <Text color="$caption" textAlign="center" typography="caption">
              Searching...
            </Text>
          </Center>
        ) : hits.length ? (
          <VStack gap="16px">
            {hits.map((item, i) => (
              <Link
                key={item.url + i}
                className={css({ display: 'contents' })}
                href={item.url}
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
                      <MarkdownParser
                        markdown={item.text}
                        render={(content) => (
                          <Text>
                            {splitByQuery(content, query).map((part, idx) =>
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
                        )}
                      />
                    </Text>
                  </VStack>
                </VStack>
              </Link>
            ))}
          </VStack>
        ) : (
          <Center py="40px">
            <Text color="$caption" textAlign="center" typography="caption">
              No search results found.
            </Text>
          </Center>
        )}
      </VStack>
    </Grid>
  )
}

export { Result as SearchResult }
