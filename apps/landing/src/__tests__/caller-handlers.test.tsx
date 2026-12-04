import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'
import Link from 'next/link'

import { ExampleContainer, ExampleProvider } from '@/components/app/example'
import { Dimmer } from '@/components/dimmer'
import { HeaderGnbIcon } from '@/components/header/header-gnb-icon'
import { HeaderProvider } from '@/components/header/header-provider'
import { SideMenuClickDetector } from '@/components/mobile-menu/side-menu-click-detector'
import { Search } from '@/components/search'
import { SearchContext } from '@/components/search/provider'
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
          <Link aria-label="side menu" href="/documentation/overview">
            Leaf item
          </Link>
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
