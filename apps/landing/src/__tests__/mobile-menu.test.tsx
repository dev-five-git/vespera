import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import { MobileMenu } from '@/components/mobile-menu'
import {
  SheetRoute,
  SheetRouteBoundary,
  SheetRouter,
} from '@/components/sheet/router'

function tree() {
  return (
    <SheetRouter defaultRoute="mobile-menu">
      <SheetRoute name="mobile-menu">
        <MobileMenu />
      </SheetRoute>
      <SheetRouteBoundary name="mobile-menu">menu is open</SheetRouteBoundary>
    </SheetRouter>
  )
}

describe('MobileMenu', () => {
  it('links About us to the about page', () => {
    const { getByText } = render(tree())

    expect(getByText('About us').closest('a')?.getAttribute('href')).toBe(
      '/about-us',
    )
  })

  it('closes the sheet when About us is followed', () => {
    const { getByText, queryByText } = render(tree())
    expect(queryByText('menu is open')).toBeTruthy()

    fireEvent.click(getByText('About us'))

    expect(queryByText('menu is open')).toBeNull()
  })

  it('expands a parent item as a button and keeps the sheet open', () => {
    const { getByText, queryByText, container } = render(tree())

    const parent = getByText('Core Concepts').closest('button')
    expect(parent?.getAttribute('aria-expanded')).toBe('false')
    expect(container.querySelector('a[href="#"]')).toBeNull()

    fireEvent.click(getByText('Core Concepts'))

    expect(parent?.getAttribute('aria-expanded')).toBe('true')
    expect(queryByText('menu is open')).toBeTruthy()
  })
})
