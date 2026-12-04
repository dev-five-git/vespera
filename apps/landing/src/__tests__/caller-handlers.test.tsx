import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import { Dimmer } from '@/components/dimmer'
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
})
