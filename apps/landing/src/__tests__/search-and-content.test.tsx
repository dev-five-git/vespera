import { afterEach, describe, expect, it } from 'bun:test'
import { render, waitFor } from 'bun-test-env-dom'

import { sourceUrlForPath } from '@/app/documentation/_components/edit'
import { MarkdownParser } from '@/components/markdown-parser'
import { buildSearchHref } from '@/components/search/form'
import { escapeRegExp, splitByQuery } from '@/components/search/highlight'
import { SearchContext } from '@/components/search/provider'
import { SearchResult } from '@/components/search/result'

const realFetch = globalThis.fetch
afterEach(() => {
  globalThis.fetch = realFetch
})

function searchValue(query: string) {
  return {
    value: query,
    debouncedValue: query,
    setValue: () => {},
    dimmed: false,
    setDimmed: () => {},
    insideClickRefs: { current: new Set<HTMLElement>() },
  }
}

function jsonFetch(body: unknown) {
  globalThis.fetch = (async () =>
    new Response(JSON.stringify(body))) as unknown as typeof fetch
}

describe('search highlighting', () => {
  it('matches regular-expression metacharacters literally', () => {
    expect(escapeRegExp('a.b*c?(d)[e]\\f')).toBe(
      'a\\.b\\*c\\?\\(d\\)\\[e\\]\\\\f',
    )
    expect(splitByQuery('what? (yes)', '?')).toEqual(['what', '?', ' (yes)'])
    expect(splitByQuery('a.b axb', '.')).toEqual(['a', '.', 'b axb'])
    expect(splitByQuery('Hello World', 'world')).toEqual([
      'Hello ',
      'World',
      '',
    ])
  })

  it('renders a query with metacharacters without throwing', () => {
    jsonFetch([{ title: 'Use (parens) and ?', text: 'plain body', url: '/p' }])

    const { getByText } = render(
      <SearchContext.Provider value={searchValue('(')}>
        <SearchResult />
      </SearchContext.Provider>,
    )

    return waitFor(() => expect(getByText('Use (parens) and ?')).toBeTruthy())
  })

  it('ignores a response for an older query', async () => {
    const pending: ((body: unknown) => void)[] = []
    globalThis.fetch = (() =>
      new Promise<Response>((resolve) => {
        pending.push((body) => resolve(new Response(JSON.stringify(body))))
      })) as unknown as typeof fetch

    const alpha = [{ title: 'alpha doc', text: 'alpha body', url: '/a' }]
    const beta = [{ title: 'beta doc', text: 'beta body', url: '/b' }]

    const { rerender, getByText, queryByText } = render(
      <SearchContext.Provider value={searchValue('alpha')}>
        <SearchResult />
      </SearchContext.Provider>,
    )
    rerender(
      <SearchContext.Provider value={searchValue('beta')}>
        <SearchResult />
      </SearchContext.Provider>,
    )

    // The newer request answers first, then the stale one arrives.
    pending[1](beta)
    await waitFor(() => expect(getByText('beta doc')).toBeTruthy())
    pending[0](alpha)
    await new Promise((resolve) => setTimeout(resolve, 50))

    expect(getByText('beta doc')).toBeTruthy()
    expect(queryByText('alpha doc')).toBeNull()
  })
})

describe('buildSearchHref', () => {
  it('percent-encodes characters that are special in a query string', () => {
    const query = 'a&b #c+d'
    const href = buildSearchHref(query)

    expect(href).toBe('?search=a%26b+%23c%2Bd')
    expect(new URLSearchParams(href.slice(1)).get('search')).toBe(query)
  })
})

describe('MarkdownParser', () => {
  it('keeps the content of the latest markdown when an older parse finishes last', async () => {
    const slow = Array.from(
      { length: 4000 },
      (_, i) =>
        `paragraph ${i} with *emphasis* and [link](https://example.com/${i})`,
    ).join('\n\n')

    const probe = (markdown: string) => (
      <MarkdownParser
        markdown={markdown}
        render={(content) => <p data-testid="out">{content}</p>}
      />
    )

    const { rerender, getByTestId } = render(probe(slow))
    rerender(probe('fast body'))

    await waitFor(() =>
      expect(getByTestId('out').textContent).toBe('fast body'),
    )
    // Give the slow parse time to finish; its result must be discarded.
    await new Promise((resolve) => setTimeout(resolve, 1500))
    expect(getByTestId('out').textContent).toBe('fast body')
  })
})

describe('sourceUrlForPath', () => {
  const repo =
    'https://github.com/dev-five-git/vespera/blob/main/apps/landing/src/app/documentation'

  it('links a nested documentation page to its MDX source', () => {
    expect(sourceUrlForPath('/documentation/api/api-3')).toBe(
      `${repo}/%5B...name%5D/api.api-3.mdx`,
    )
  })

  it('links a top-level documentation page to its MDX source', () => {
    expect(sourceUrlForPath('/documentation/overview')).toBe(
      `${repo}/%5B...name%5D/overview.mdx`,
    )
  })

  it('links the documentation index to its page file', () => {
    expect(sourceUrlForPath('/documentation')).toBe(`${repo}/page.tsx`)
  })
})
