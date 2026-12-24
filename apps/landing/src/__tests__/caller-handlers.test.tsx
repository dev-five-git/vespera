import { describe, expect, it } from 'bun:test'
import { fireEvent, render, waitFor } from 'bun-test-env-dom'
import Link from 'next/link'

import { ExampleContainer, ExampleProvider } from '@/components/app/example'
import { Dimmer } from '@/components/dimmer'
import { HeaderGnbIcon } from '@/components/header/header-gnb-icon'
import { HeaderProvider } from '@/components/header/header-provider'
import { SideMenuClickDetector } from '@/components/mobile-menu/side-menu-click-detector'
import { Search } from '@/components/search'
import { SearchContext } from '@/components/search/provider'
import { SearchResult } from '@/components/search/result'
import { SearchSheetRouteContainer } from '@/components/search-sheet/route-container'
import { SheetBoundary, SheetProvider, SheetTrigger } from '@/components/sheet'
import { ContainerAnimator } from '@/components/sheet/container-animator'
import {
  SheetRouter,
  SheetRouteTrigger,
  useSheetRouter,
} from '@/components/sheet/router'

function RouteProbe() {
  const { route } = useSheetRouter()
  return <p data-testid="route">{String(route)}</p>
}

// A caller's onClick / onAnimationEnd is passed through the component's own
// spread. These cases fail when the spread replaces the internal handler.
describe('caller handlers are composed, not replaced', () => {
  it('runs the caller onClick and still toggles the route', () => {
    const calls: string[] = []
    const { getByText, getByTestId } = render(
      <SheetRouter>
        <SheetRouteTrigger name="menu" onClick={() => calls.push('caller')}>
          Menu
        </SheetRouteTrigger>
        <RouteProbe />
      </SheetRouter>,
    )

    fireEvent.click(getByText('Menu'))

    expect(calls).toEqual(['caller'])
    expect(getByTestId('route').textContent).toBe('menu')
  })

  it('runs the caller onClick and still toggles the sheet', () => {
    const calls: string[] = []
    const { getByText, queryByText } = render(
      <SheetProvider>
        <SheetTrigger onClick={() => calls.push('caller')}>Toggle</SheetTrigger>
        <SheetBoundary>
          <p>sheet open</p>
        </SheetBoundary>
      </SheetProvider>,
    )

    fireEvent.click(getByText('Toggle'))

    expect(calls).toEqual(['caller'])
    expect(queryByText('sheet open')).not.toBeNull()
  })

  it('runs a caller onAnimationEnd and still unmounts the closed container', () => {
    const ends: string[] = []
    const onAnimationEnd = () => ends.push('caller')
    const { getByLabelText, queryByLabelText, rerender } = render(
      <ContainerAnimator
        aria-label="side-bar"
        isOpen
        onAnimationEnd={onAnimationEnd}
        setIsOpen={() => {}}
      >
        <p>inside</p>
      </ContainerAnimator>,
    )
    fireEvent(
      getByLabelText('side-bar'),
      new Event('animationend', { bubbles: true }),
    )

    rerender(
      <ContainerAnimator
        aria-label="side-bar"
        isOpen={false}
        onAnimationEnd={onAnimationEnd}
        setIsOpen={() => {}}
      >
        <p>inside</p>
      </ContainerAnimator>,
    )
    fireEvent(
      getByLabelText('side-bar'),
      new Event('animationend', { bubbles: true }),
    )

    expect(ends).toEqual(['caller', 'caller'])
    expect(queryByLabelText('side-bar')).toBeNull()
  })

  it('runs a caller onAnimationEnd and still unmounts the dimmer after it fades out', () => {
    const ends: string[] = []
    const onAnimationEnd = () => ends.push('caller')
    const { container, rerender } = render(
      <Dimmer dimmed onAnimationEnd={onAnimationEnd} />,
    )
    const dimmer = () => container.firstElementChild as HTMLElement | null
    expect(dimmer()).not.toBeNull()
    // The fade-in ends first, so the dimmer is fully shown before it fades out.
    fireEvent(
      dimmer() as HTMLElement,
      new Event('animationend', { bubbles: true }),
    )

    rerender(<Dimmer dimmed={false} onAnimationEnd={onAnimationEnd} />)
    fireEvent(
      dimmer() as HTMLElement,
      new Event('animationend', { bubbles: true }),
    )

    expect(ends).toEqual(['caller', 'caller'])
    expect(dimmer()).toBeNull()
  })

  it('runs a caller onClick on the search input and still dims the page', () => {
    const calls: string[] = []
    let dimmed = false
    const { getByPlaceholderText } = render(
      <SearchContext.Provider
        value={
          {
            value: '',
            debouncedValue: '',
            setValue: () => {},
            dimmed,
            setDimmed: (next: boolean) => {
              dimmed = next
            },
            insideClickRefs: { current: new Set<HTMLElement>() },
          } as unknown as React.ContextType<typeof SearchContext>
        }
      >
        <Search
          onClick={() => calls.push('caller')}
          placeholder="Search documentation"
        />
      </SearchContext.Provider>,
    )

    fireEvent.click(getByPlaceholderText('Search documentation'))

    expect(calls).toEqual(['caller'])
    expect(dimmed).toBe(true)
  })

  it('runs a caller onChange on the search input and still sends the query to the context', () => {
    const calls: string[] = []
    const queries: string[] = []
    const { getByPlaceholderText } = render(
      <SearchContext.Provider
        value={
          {
            value: '',
            debouncedValue: '',
            setValue: (next: string) => queries.push(next),
            dimmed: false,
            setDimmed: () => {},
            insideClickRefs: { current: new Set<HTMLElement>() },
          } as unknown as React.ContextType<typeof SearchContext>
        }
      >
        <Search
          onChange={(e) => calls.push(e.target.value)}
          placeholder="Search documentation"
        />
      </SearchContext.Provider>,
    )

    fireEvent.change(getByPlaceholderText('Search documentation'), {
      target: { value: 'hooks' },
    })

    expect(calls).toEqual(['hooks'])
    expect(queries).toEqual(['hooks'])
  })

  it('runs a caller onClick on the side menu and still closes the sheet on a leaf click', () => {
    const calls: string[] = []
    const { getByText, queryByText } = render(
      <SheetProvider defaultOpen>
        <SideMenuClickDetector onClick={() => calls.push('caller')}>
          <Link href="/documentation/overview">Leaf item</Link>
        </SideMenuClickDetector>
        <SheetBoundary>sheet is open</SheetBoundary>
      </SheetProvider>,
    )

    fireEvent.click(getByText('Leaf item'))

    expect(calls).toEqual(['caller'])
    expect(queryByText('sheet is open')).toBeNull()
  })

  it('runs a caller onClick and onKeyDown on an example and still selects it', () => {
    const calls: string[] = []
    const { getByText } = render(
      <ExampleProvider
        examples={[{ id: 'a', title: 'A', description: '', imageUrl: '' }]}
      >
        <ExampleContainer
          onClick={() => calls.push('click')}
          onKeyDown={(e) => calls.push(`key:${e.key}`)}
          value="a"
        >
          Example A
        </ExampleContainer>
      </ExampleProvider>,
    )
    const item = getByText('Example A')

    fireEvent.click(item)
    expect(item.getAttribute('aria-pressed')).toBe('true')
    fireEvent.keyDown(item, { key: 'Enter' })

    expect(calls).toEqual(['click', 'key:Enter'])
  })

  it('adds a caller className to the header colour class instead of replacing it', () => {
    const classesOf = (props: { className?: string } = {}): string[] => {
      const { container } = render(
        <SheetRouter>
          <HeaderProvider>
            <HeaderGnbIcon icon="search" {...props} />
          </HeaderProvider>
        </SheetRouter>,
      )
      return (container.firstElementChild as HTMLElement).className
        .split(/\s+/)
        .filter(Boolean)
    }

    const plain = classesOf()
    const withCaller = classesOf({ className: 'caller-class' })

    expect(withCaller).toContain('caller-class')
    for (const name of plain) {
      expect(withCaller).toContain(name)
    }
  })
})

// A caller's ref is composed with the component's own outside-click
// registration: the caller's ref is called and the element still counts as
// inside (a caller ref that replaced it would close the overlay on the first
// click inside it).
describe('caller refs are composed, not replaced', () => {
  function searchContext(insideClickRefs: { current: Set<HTMLElement> }) {
    return {
      value: '',
      debouncedValue: 'vespera',
      setValue: () => {},
      dimmed: false,
      setDimmed: () => {},
      insideClickRefs,
    } as unknown as React.ContextType<typeof SearchContext>
  }

  it('calls a caller ref on the search input and keeps it inside the outside-click set', () => {
    const insideClickRefs = { current: new Set<HTMLElement>() }
    const seen: (HTMLElement | null)[] = []
    const { getByPlaceholderText, unmount } = render(
      <SearchContext.Provider value={searchContext(insideClickRefs)}>
        <Search
          ref={(el) => void seen.push(el)}
          placeholder="Search documentation"
        />
      </SearchContext.Provider>,
    )
    const input = getByPlaceholderText('Search documentation')

    expect(seen).toContain(input)
    expect(insideClickRefs.current.has(input)).toBe(true)

    unmount()
    expect(seen.at(-1)).toBeNull()
    expect(insideClickRefs.current.size).toBe(0)
  })

  it('calls a caller ref on the results panel and keeps it inside the outside-click set', () => {
    const insideClickRefs = { current: new Set<HTMLElement>() }
    const seen: (HTMLElement | null)[] = []
    const { container, unmount } = render(
      <SearchContext.Provider value={searchContext(insideClickRefs)}>
        <SearchResult ref={(el) => void seen.push(el)} />
      </SearchContext.Provider>,
    )
    const panel = container.firstElementChild as HTMLElement

    expect(seen).toContain(panel)
    expect(insideClickRefs.current.has(panel)).toBe(true)

    unmount()
    expect(insideClickRefs.current.size).toBe(0)
  })

  it('calls a caller ref on the sheet route container and keeps it inside the outside-click set', () => {
    const insideClickRefs = { current: new Set<HTMLElement>() }
    const seen: (HTMLElement | null)[] = []
    const { getByLabelText, unmount } = render(
      <SearchContext.Provider value={searchContext(insideClickRefs)}>
        <SheetRouter defaultRoute="search">
          <SearchSheetRouteContainer
            ref={(el) => void seen.push(el)}
            aria-label="side-bar"
            name="search"
          >
            <p>route body</p>
          </SearchSheetRouteContainer>
        </SheetRouter>
      </SearchContext.Provider>,
    )
    const sheet = getByLabelText('side-bar')

    expect(seen).toContain(sheet)
    expect(insideClickRefs.current.has(sheet)).toBe(true)

    unmount()
    expect(insideClickRefs.current.size).toBe(0)
  })
})

// The search sheet's results sit beside it, so a click on them is not an
// outside click. A caller's isInsideClick is composed with that check: it must
// not replace it, or a caller predicate saying "outside" closes the sheet on a
// click on a result.
describe('caller isInsideClick is composed with the results check', () => {
  const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

  // Without checkVisibility the sheet node counts as visible through its client
  // rects, so the outside-click handler has a node to test the target against.
  async function withClientRectVisibility(run: () => Promise<void>) {
    const realCheckVisibility = Element.prototype.checkVisibility
    const realGetClientRects = Element.prototype.getClientRects
    Element.prototype.checkVisibility = undefined as unknown as () => boolean
    Element.prototype.getClientRects = (() =>
      [{}] as unknown as DOMRectList) as () => DOMRectList
    try {
      await run()
    } finally {
      Element.prototype.checkVisibility = realCheckVisibility
      Element.prototype.getClientRects = realGetClientRects
    }
  }

  it('does not close on a click on a result when the caller predicate says outside', async () => {
    await withClientRectVisibility(async () => {
      const insideClickRefs = { current: new Set<HTMLElement>() }
      const results = document.createElement('div')
      document.body.appendChild(results)
      insideClickRefs.current.add(results)
      try {
        const { getByTestId, unmount } = render(
          <SearchContext.Provider
            value={
              {
                value: '',
                debouncedValue: 'vespera',
                setValue: () => {},
                dimmed: false,
                setDimmed: () => {},
                insideClickRefs,
              } as unknown as React.ContextType<typeof SearchContext>
            }
          >
            <SheetRouter defaultRoute="search">
              <SearchSheetRouteContainer
                isInsideClick={() => false}
                name="search"
              >
                <p>route body</p>
              </SearchSheetRouteContainer>
              <RouteProbe />
            </SheetRouter>
          </SearchContext.Provider>,
        )
        await tick()

        results.dispatchEvent(new MouseEvent('click', { bubbles: true }))
        // A close would be a state update after this event, so let it flush.
        await tick()
        await tick()
        expect(getByTestId('route').textContent).toBe('search')

        // A click anywhere else still closes it, so the listener is live.
        document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
        await waitFor(() =>
          expect(getByTestId('route').textContent).toBe('null'),
        )
        unmount()
      } finally {
        results.remove()
      }
    })
  })

  it('keeps the sheet open on a click the caller predicate counts as inside', async () => {
    await withClientRectVisibility(async () => {
      const insideClickRefs = { current: new Set<HTMLElement>() }
      // A mutable flag: the same predicate says "inside" first and "outside"
      // later, so the second click proves the outside-click listener is live.
      let inside = true
      const predicateTargets: Node[] = []
      const { getByTestId, unmount } = render(
        <SearchContext.Provider
          value={
            {
              value: '',
              debouncedValue: 'vespera',
              setValue: () => {},
              dimmed: false,
              setDimmed: () => {},
              insideClickRefs,
            } as unknown as React.ContextType<typeof SearchContext>
          }
        >
          <SheetRouter defaultRoute="search">
            <SearchSheetRouteContainer
              isInsideClick={(target) => {
                predicateTargets.push(target)
                return inside
              }}
              name="search"
            >
              <p>route body</p>
            </SearchSheetRouteContainer>
            <RouteProbe />
          </SheetRouter>
        </SearchContext.Provider>,
      )
      await tick()

      document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await tick()
      await tick()
      // Positive control: the listener ran and reached the caller predicate,
      // so a missing or detached listener cannot pass this case.
      expect(predicateTargets).toContain(document.body)
      expect(getByTestId('route').textContent).toBe('search')

      inside = false
      document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await waitFor(() => expect(getByTestId('route').textContent).toBe('null'))
      unmount()
    })
  })
})
