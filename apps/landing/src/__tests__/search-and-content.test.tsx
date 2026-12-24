import { afterEach, describe, expect, it } from 'bun:test'
import { act, fireEvent, render, waitFor } from 'bun-test-env-dom'
import { useEffect } from 'react'

import { sourceUrlForPath } from '@/app/documentation/_components/edit'
import { buildSearchHref } from '@/components/search/form'
import {
  escapeRegExp,
  excerpt,
  splitByQuery,
} from '@/components/search/highlight'
import {
  Provider as SearchProvider,
  SearchContext,
  useSearchContext,
} from '@/components/search/provider'
import { desktopResultLeft, SearchResult } from '@/components/search/result'
import { SheetRouter, useSheetRouter } from '@/components/sheet/router'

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

  it('shows the part of the page that matches, not the start of the page', async () => {
    const page = Array.from({ length: 40 }, (_, i) => `line ${i}`)
    page[30] = `${'some words '.repeat(60)}the timeout of a dispatch`
    jsonFetch([{ title: 'Limits', text: page.join('\n'), url: '/limits' }])

    const { getByText } = render(
      <SearchContext.Provider value={searchValue('Timeout')}>
        <SearchResult />
      </SearchContext.Provider>,
    )

    const match = await waitFor(() => getByText('timeout'))
    // The panel cuts the text off after six lines, so the match has to be near
    // the start: here two lines into the long line that holds it.
    const shown = match.parentElement!.textContent
    expect(shown).toStartWith('… ')
    expect(shown.indexOf('timeout')).toBeLessThan(150)
    expect(shown).toContain('the timeout of a dispatch\nline 31')
    expect(shown).not.toContain('line 29')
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

describe('search loading state', () => {
  it('shows a loading row, not the empty message, before the first search resolves', () => {
    globalThis.fetch = (() =>
      new Promise<Response>(() => {})) as unknown as typeof fetch

    const { getByText, queryByText } = render(
      <SearchContext.Provider value={searchValue('alpha')}>
        <SearchResult />
      </SearchContext.Provider>,
    )

    expect(getByText('Searching...')).toBeTruthy()
    expect(queryByText('No search results found.')).toBeNull()
  })

  it('hides hits for the previous query while the new query loads', async () => {
    const pending: ((body: unknown) => void)[] = []
    globalThis.fetch = (() =>
      new Promise<Response>((resolve) => {
        pending.push((body) => resolve(new Response(JSON.stringify(body))))
      })) as unknown as typeof fetch

    const alpha = [{ title: 'alpha doc', text: 'alpha body', url: '/a' }]
    const tree = (query: string) => (
      <SearchContext.Provider value={searchValue(query)}>
        <SearchResult />
      </SearchContext.Provider>
    )

    const { rerender, getByText, queryByText } = render(tree('alpha'))
    pending[0](alpha)
    await waitFor(() => expect(getByText('alpha doc')).toBeTruthy())

    rerender(tree('beta'))

    expect(queryByText('alpha doc')).toBeNull()
    expect(queryByText('No search results found.')).toBeNull()
    expect(getByText('Searching...')).toBeTruthy()
  })
})

describe('excerpt', () => {
  it('starts with the line of the first match', () => {
    expect(excerpt('one\ntwo\nthree TWO\nfour', 'two')).toBe(
      'two\nthree TWO\nfour',
    )
    expect(excerpt('one\ntwo', 'ONE')).toBe('one\ntwo')
  })

  it('starts with the page when only the title matches', () => {
    expect(excerpt('one\ntwo', 'title')).toBe('one\ntwo')
  })

  it('starts with a whole word when the match stands far into its line', () => {
    const line = 'word '.repeat(100) + '(match) after'
    const shown = excerpt(`before\n${line}\nnext`, '(match)')
    expect(shown).toMatch(/^… (word )+\(match\) after\nnext$/)
    expect(shown.indexOf('(match)')).toBeLessThan(110)
  })

  it('is short, however long the page is', () => {
    expect(excerpt('word '.repeat(10_000), 'word')).toHaveLength(1000)
  })
})

describe('search results and outside clicks', () => {
  it('closes the dimmed results when a result is followed', async () => {
    jsonFetch([{ title: 'alpha doc', text: 'alpha body', url: '/a' }])

    function Probe() {
      const { dimmed, setDimmed, setValue } = useSearchContext()
      useEffect(() => {
        setValue('alpha')
        setDimmed(true)
      }, [setDimmed, setValue])
      return (
        <>
          <p data-testid="dimmed">{String(dimmed)}</p>
          <SearchResult />
        </>
      )
    }

    const { getByTestId, getByText } = render(
      <SearchProvider>
        <Probe />
      </SearchProvider>,
    )

    // The query is debounced (750 ms) before the results load.
    await waitFor(() => getByText('alpha doc'), { timeout: 3000 })
    fireEvent.click(getByText('alpha doc'))

    // The layout persists across navigation, so the overlay must close here.
    expect(getByTestId('dimmed').textContent).toBe('false')
  })

  it('closes the mobile search route when a result is followed', async () => {
    jsonFetch([{ title: 'alpha doc', text: 'alpha body', url: '/a' }])

    function Probe() {
      const { setValue } = useSearchContext()
      const { route } = useSheetRouter()
      useEffect(() => {
        setValue('alpha')
      }, [setValue])
      return (
        <>
          <p data-testid="route">{String(route)}</p>
          <SearchResult />
        </>
      )
    }

    const { getByTestId, getByText } = render(
      <SheetRouter defaultRoute="search">
        <SearchProvider>
          <Probe />
        </SearchProvider>
      </SheetRouter>,
    )

    await waitFor(() => getByText('alpha doc'), { timeout: 3000 })
    fireEvent.click(getByText('alpha doc'))

    expect(getByTestId('route').textContent).toBe('null')
  })

  it('anchors the desktop results to the input after a resize', () => {
    // At phone width the input has no layout box (0 wide).
    let inputWidth = 0
    const input = document.createElement('input')
    document.body.appendChild(input)
    input.getBoundingClientRect = () =>
      ({
        left: 600,
        width: inputWidth,
        top: 0,
        right: 0,
        bottom: 0,
        height: 0,
        x: 0,
        y: 0,
        toJSON() {},
      }) as DOMRect
    const value = {
      value: '',
      debouncedValue: '',
      setValue: () => {},
      dimmed: true,
      setDimmed: () => {},
      insideClickRefs: { current: new Set<HTMLElement>([input]) },
    }

    const { container } = render(
      <SearchContext.Provider value={value}>
        <SearchResult />
      </SearchContext.Provider>,
    )
    const panel = container.firstElementChild as HTMLElement
    const anchor = () => panel.style.getPropertyValue('--left-3-')

    expect(anchor()).toBe('50%')

    // Widening the window lays the input out; the panel must follow it.
    inputWidth = 300
    act(() => {
      window.dispatchEvent(new Event('resize'))
    })
    // Input left 600 + width 300 - the 500px panel = the panel's right edge on
    // the input's right edge.
    expect(anchor()).toBe('400px')

    input.remove()
  })
})

describe('desktopResultLeft', () => {
  it('skips inputs that are not laid out', () => {
    const hidden = document.createElement('input')
    const shown = document.createElement('input')
    hidden.getBoundingClientRect = () => ({ left: 0, width: 0 }) as DOMRect
    shown.getBoundingClientRect = () => ({ left: 500, width: 200 }) as DOMRect
    // Input left 500 + width 200 - the 500px panel.
    expect(desktopResultLeft([hidden, shown])).toBe('200px')
    expect(desktopResultLeft([hidden])).toBe('50%')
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
