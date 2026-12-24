import { css } from '@devup-ui/react'
import { afterEach, describe, expect, it } from 'bun:test'
import { act, fireEvent, render, waitFor } from 'bun-test-env-dom'
import {
  AppRouterContext,
  type AppRouterInstance,
} from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import AboutUsPage from '@/app/about-us/page'
import DocumentationLayout from '@/app/documentation/layout'
import HomePage from '@/app/page'
import { Footer } from '@/components/footer'
import { HeaderContainer } from '@/components/header/header-container'
import { HeaderProvider } from '@/components/header/header-provider'
import { MobileMenu } from '@/components/mobile-menu'
import { Search } from '@/components/search'
import {
  SearchContext,
  SearchContextBoundary,
  SearchProvider,
} from '@/components/search/provider'
import { SearchResult } from '@/components/search/result'
import { SearchSheet } from '@/components/search-sheet'
import {
  SheetRoute,
  SheetRouter,
  SheetRouteTrigger,
} from '@/components/sheet/router'

const realFetch = globalThis.fetch
afterEach(() => {
  globalThis.fetch = realFetch
  document.body.style.removeProperty('overflow')
})

// Any query but `none` matches the one page of the index.
function searchFor(query: string) {
  globalThis.fetch = (async () =>
    new Response(
      JSON.stringify(
        query === 'none'
          ? []
          : [{ title: 'Page', text: `${query} body`, url: '/page' }],
      ),
    )) as unknown as typeof fetch
  return (
    <SearchContext.Provider
      value={{
        value: query,
        debouncedValue: query,
        setValue: () => {},
        dimmed: true,
        setDimmed: () => {},
        insideClickRefs: { current: new Set<HTMLElement>() },
      }}
    >
      <SearchResult />
    </SearchContext.Provider>
  )
}

function openSheet(name: string) {
  return (
    <AppRouterContext.Provider value={{} as AppRouterInstance}>
      <SearchProvider>
        <SheetRouter defaultRoute={name}>
          <SheetRoute name="mobile-menu">
            <SheetRoute name="search">
              <MobileMenu />
              <SearchSheet />
            </SheetRoute>
          </SheetRoute>
        </SheetRouter>
      </SearchProvider>
    </AppRouterContext.Provider>
  )
}

function home() {
  return (
    <SheetRouter>
      <HeaderProvider>
        <HomePage />
      </HeaderProvider>
    </SheetRouter>
  )
}

// Browsers skip a link without a box when the reader presses Tab.
describe('keyboard access to links', () => {
  const noBox = css({ display: 'contents' })
  const withoutBox = (container: HTMLElement) =>
    [...container.querySelectorAll('a')]
      .filter((link) => link.classList.contains(noBox))
      .map((link) => link.textContent)

  it('reaches every link of the footer', () => {
    expect(withoutBox(render(<Footer />).container)).toEqual([])
  })

  it('reaches every link of the mobile menu', () => {
    expect(withoutBox(render(openSheet('mobile-menu')).container)).toEqual([])
  })

  it('reaches the search results', async () => {
    const { container, getByText } = render(searchFor('query'))
    await waitFor(() => expect(getByText('Page')).toBeTruthy())
    expect(withoutBox(container)).toEqual([])
  })
})

describe('search', () => {
  it('opens for a reader who tabs to the field and never clicks it', () => {
    const { getByPlaceholderText, queryByText } = render(
      <SearchProvider>
        <Search />
        <SearchContextBoundary state="dimmed">results</SearchContextBoundary>
      </SearchProvider>,
    )
    expect(queryByText('results')).toBeNull()
    fireEvent.change(getByPlaceholderText('Search documentation'), {
      target: { value: 'dispatch' },
    })
    expect(queryByText('results')).toBeTruthy()
  })
})

describe('search status', () => {
  it('is announced from one element that stays in the page', async () => {
    const { getByRole, rerender } = render(searchFor('query'))
    const status = getByRole('status')
    expect(status.textContent).toBe('Searching...')

    await waitFor(() => expect(status.textContent).toBe('1 result'))

    rerender(searchFor('none'))
    await waitFor(() =>
      expect(status.textContent).toBe('No search results found.'),
    )
    expect(getByRole('status')).toBe(status)
  })
})

describe('sheets', () => {
  // The name of an element without a role is not read out.
  it('have no name that nothing announces', () => {
    for (const name of ['mobile-menu', 'search']) {
      const { container, unmount } = render(openSheet(name))
      const plain = [...container.querySelectorAll('div[aria-label]')]
      expect(plain.filter((el) => !el.hasAttribute('role'))).toEqual([])
      unmount()
    }
    expect(
      render(openSheet('mobile-menu')).getByRole('navigation', {
        name: 'Menu',
      }),
    ).toBeTruthy()
  })

  it('tell from their trigger whether they are open', () => {
    const { getByRole } = render(
      <SheetRouter>
        <SheetRouteTrigger name="menu">Toggle menu</SheetRouteTrigger>
      </SheetRouter>,
    )
    const trigger = getByRole('button', { name: 'Toggle menu' })
    expect(trigger.getAttribute('aria-expanded')).toBe('false')

    act(() => {
      fireEvent.click(trigger)
    })
    expect(trigger.getAttribute('aria-expanded')).toBe('true')
  })
})

describe('page outline', () => {
  const outline = (container: HTMLElement) =>
    [...container.querySelectorAll('h1,h2,h3,h4,h5,h6')].map(
      (heading) => `${heading.tagName} ${heading.textContent}`,
    )

  it('of every page: a header and a footer around it', () => {
    const { container } = render(
      <SearchProvider>
        <SheetRouter>
          <HeaderProvider>
            <HeaderContainer>Vespera</HeaderContainer>
            <Footer />
          </HeaderProvider>
        </SheetRouter>
      </SearchProvider>,
    )
    expect(container.querySelector('header')?.textContent).toBe('Vespera')
    expect(container.querySelector('footer')?.textContent).toContain('DEVFIVE')
  })

  it('of the home page', () => {
    const { container, getAllByRole } = render(home())
    expect(getAllByRole('main')).toHaveLength(1)
    expect(outline(container)).toEqual([
      'H1 The fastest way to ship documented Rust APIs.',
      'H2 FastAPI-grade DX, Rust-grade performance',
      'H3 Zero-config OpenAPI 3.1',
      'H3 Type-safe validation',
      'H3 Embed Rust in Spring',
      'H3 Microsecond dispatch',
      'H2 Microsecond dispatch, multi-GiB/s streaming',
      'H2 Zero to documented API in three steps',
      'H2 Join our community',
    ])
  })

  it('of the about page', () => {
    const { container, getAllByRole } = render(<AboutUsPage />)
    expect(getAllByRole('main')).toHaveLength(1)
    expect(outline(container)[0]).toStartWith('H1 ')
  })

  it('of the documentation: the text is the main part, the menus are not', () => {
    const { getAllByRole, getByRole } = render(
      <PathnameContext.Provider value="/documentation/overview">
        <DocumentationLayout>
          <h1>Overview page</h1>
        </DocumentationLayout>
      </PathnameContext.Provider>,
    )
    const [main, ...others] = getAllByRole('main')
    expect(others).toEqual([])
    expect(main.textContent).toBe('Overview page')
    expect(
      getByRole('navigation', { name: 'Documentation' }).textContent,
    ).toContain('Installation')
    expect(getByRole('navigation', { name: 'Contents' })).toBeTruthy()
  })
})
