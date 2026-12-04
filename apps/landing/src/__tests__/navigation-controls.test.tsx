import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'
import Link from 'next/link'

import { SideMenuClickDetector } from '@/components/mobile-menu/side-menu-click-detector'
import { SheetBoundary, SheetProvider } from '@/components/sheet'
import {
  SheetRouteBoundary,
  SheetRouter,
  SheetRouteTrigger,
} from '@/components/sheet/router'

const expandableHref = '#'

describe('SheetRouteTrigger', () => {
  it('opens its own route while another route is open', () => {
    const { getByText, queryByText } = render(
      <SheetRouter defaultRoute="search">
        <SheetRouteTrigger name="menu">Toggle menu</SheetRouteTrigger>
        <SheetRouteBoundary name="search">search open</SheetRouteBoundary>
        <SheetRouteBoundary name="menu">menu open</SheetRouteBoundary>
      </SheetRouter>,
    )

    fireEvent.click(getByText('Toggle menu'))

    expect(queryByText('menu open')).toBeTruthy()
    expect(queryByText('search open')).toBeNull()
  })

  it('closes its own route when it is already open', () => {
    const { getByText, queryByText } = render(
      <SheetRouter defaultRoute="menu">
        <SheetRouteTrigger name="menu">Toggle menu</SheetRouteTrigger>
        <SheetRouteBoundary name="menu">menu open</SheetRouteBoundary>
      </SheetRouter>,
    )

    fireEvent.click(getByText('Toggle menu'))

    expect(queryByText('menu open')).toBeNull()
  })
})

describe('SideMenuClickDetector', () => {
  it('closes the sheet when a leaf item is clicked', () => {
    const { getByText, queryByText } = render(
      <SheetProvider defaultOpen>
        <SideMenuClickDetector>
          <Link aria-label="side menu" href="/documentation/overview">
            Leaf item
          </Link>
        </SideMenuClickDetector>
        <SheetBoundary>sheet is open</SheetBoundary>
      </SheetProvider>,
    )

    expect(queryByText('sheet is open')).toBeTruthy()
    fireEvent.click(getByText('Leaf item'))
    expect(queryByText('sheet is open')).toBeNull()
  })

  it('keeps the sheet open when an expandable parent is clicked', () => {
    const { getByText, queryByText } = render(
      <SheetProvider defaultOpen>
        <SideMenuClickDetector>
          {/* Expandable parents link to '#', as SideMenu does. */}
          <Link
            aria-expanded="false"
            aria-label="side menu"
            href={expandableHref}
          >
            Parent item
          </Link>
        </SideMenuClickDetector>
        <SheetBoundary>sheet is open</SheetBoundary>
      </SheetProvider>,
    )

    fireEvent.click(getByText('Parent item'))
    expect(queryByText('sheet is open')).toBeTruthy()
  })
})
