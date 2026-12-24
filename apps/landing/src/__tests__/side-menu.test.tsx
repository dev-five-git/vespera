import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import { SideMenu } from '@/components/side-menu'

const CHILD_MENUS = [{ label: 'Child one', value: 'child-1' }]

function renderParent() {
  return render(
    <SideMenu childMenus={CHILD_MENUS} value="parent">
      Parent item
    </SideMenu>,
  )
}

describe('SideMenu parent item', () => {
  it('renders as a button with aria-expanded, never a link to #', () => {
    const { container } = renderParent()

    const button = container.querySelector('button')
    expect(button?.textContent).toContain('Parent item')
    expect(button?.getAttribute('aria-expanded')).toBe('false')
    expect(container.querySelector('a[href="#"]')).toBeNull()
  })

  it('toggles its children without creating a link or navigating', () => {
    const { container } = renderParent()
    const button = container.querySelector('button')
    if (!button) throw new Error('parent item is not a button')

    fireEvent.click(button)
    expect(button.getAttribute('aria-expanded')).toBe('true')
    expect(container.querySelector('a[href="#"]')).toBeNull()

    fireEvent.click(button)
    expect(button.getAttribute('aria-expanded')).toBe('false')
    expect(container.querySelector('a[href="#"]')).toBeNull()
  })
})

describe('SideMenu leaf item', () => {
  it('links to its documentation page', () => {
    const { getByRole } = render(<SideMenu value="overview">Overview</SideMenu>)

    // Found by its own text: a screen reader reads that, not one common name.
    expect(getByRole('link', { name: 'Overview' }).getAttribute('href')).toBe(
      '/documentation/overview',
    )
  })
})

describe('SideMenu and the page being shown', () => {
  function menuAt(pathname: string) {
    return (
      <PathnameContext.Provider value={pathname}>
        <SideMenu value="overview">Overview</SideMenu>
        <SideMenu childMenus={CHILD_MENUS} value="parent">
          Parent item
        </SideMenu>
      </PathnameContext.Provider>
    )
  }
  const current = (container: HTMLElement) =>
    [...container.querySelectorAll('[aria-current="page"]')].map(
      (link) => link.textContent,
    )

  it('marks the page from the first render on', () => {
    const { container, getByRole } = render(menuAt('/documentation/overview'))

    expect(current(container)).toEqual(['Overview'])
    expect(getByRole('button').getAttribute('aria-expanded')).toBe('false')
  })

  it('follows a navigation the menu had no part in', () => {
    const { container, getByRole, rerender } = render(
      menuAt('/documentation/overview'),
    )

    rerender(menuAt('/documentation/parent/child-1'))
    expect(current(container)).toEqual(['Child one'])
    expect(getByRole('button').getAttribute('aria-expanded')).toBe('true')

    // Leaving the group does not close it under the reader's pointer.
    rerender(menuAt('/documentation/overview'))
    expect(current(container)).toEqual(['Overview'])
    expect(getByRole('button').getAttribute('aria-expanded')).toBe('true')
  })

  it('shows a group with the page in it as selected only while it is closed', () => {
    const { container, getByRole } = render(
      menuAt('/documentation/parent/child-1'),
    )
    const button = getByRole('button')
    const child = container.querySelector('[aria-current="page"] > *')
    const selected = child?.className.split(' ') ?? []
    const isSelected = () =>
      button.className.split(' ').filter((name) => selected.includes(name))
    const opened = isSelected()

    fireEvent.click(button)

    expect(button.getAttribute('aria-expanded')).toBe('false')
    expect(isSelected().length).toBeGreaterThan(opened.length)
  })
})
