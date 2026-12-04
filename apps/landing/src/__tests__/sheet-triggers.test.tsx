import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import { SheetBoundary, SheetProvider, SheetTrigger } from '@/components/sheet'
import {
  SheetRouter,
  SheetRouteTrigger,
  useSheetRouter,
} from '@/components/sheet/router'

function RouteProbe() {
  const { route } = useSheetRouter()
  return <p data-testid="route">{String(route)}</p>
}

describe('asChild triggers keep the child onClick', () => {
  it('runs the child handler and still toggles the route', () => {
    const calls: string[] = []
    const { getByText, getByTestId } = render(
      <SheetRouter>
        <SheetRouteTrigger asChild name="menu">
          <button onClick={() => calls.push('child')} type="button">
            Menu
          </button>
        </SheetRouteTrigger>
        <RouteProbe />
      </SheetRouter>,
    )

    fireEvent.click(getByText('Menu'))

    expect(calls).toEqual(['child'])
    expect(getByTestId('route').textContent).toBe('menu')
  })

  it('runs the child handler and still toggles the sheet', () => {
    const calls: string[] = []
    const { getByText, queryByText } = render(
      <SheetProvider>
        <SheetTrigger asChild>
          <button onClick={() => calls.push('child')} type="button">
            Toggle
          </button>
        </SheetTrigger>
        <SheetBoundary>
          <p>sheet open</p>
        </SheetBoundary>
      </SheetProvider>,
    )

    expect(queryByText('sheet open')).toBeNull()
    fireEvent.click(getByText('Toggle'))

    expect(calls).toEqual(['child'])
    expect(queryByText('sheet open')).not.toBeNull()
  })
})
