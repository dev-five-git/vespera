import { afterEach, describe, expect, it } from 'bun:test'
import { render, waitFor } from 'bun-test-env-dom'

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

function renderSearch(query: string) {
  return render(
    <SearchContext.Provider value={searchValue(query)}>
      <SearchResult />
    </SearchContext.Provider>,
  )
}

describe('search index failures', () => {
  it('reports an unavailable search when the index answers an error status', async () => {
    globalThis.fetch = (async () =>
      new Response('<html>oops</html>', {
        status: 500,
      })) as unknown as typeof fetch

    const { getByText, queryByText } = renderSearch('alpha')

    await waitFor(() =>
      expect(getByText('Search is unavailable.')).toBeTruthy(),
    )
    expect(queryByText('No search results found.')).toBeNull()
  })

  it('reports an unavailable search when the request rejects', async () => {
    globalThis.fetch = (async () => {
      throw new TypeError('network down')
    }) as unknown as typeof fetch

    const { getByText, queryByText } = renderSearch('alpha')

    await waitFor(() =>
      expect(getByText('Search is unavailable.')).toBeTruthy(),
    )
    expect(queryByText('No search results found.')).toBeNull()
  })

  it('still reports no results for a healthy index without a match', async () => {
    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify([{ title: 'beta', text: 'beta body', url: '/b' }]),
      )) as unknown as typeof fetch

    const { getByText, queryByText } = renderSearch('alpha')

    await waitFor(() =>
      expect(getByText('No search results found.')).toBeTruthy(),
    )
    expect(queryByText('Search is unavailable.')).toBeNull()
  })
})
