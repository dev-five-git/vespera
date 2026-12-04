import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import { SideMenu } from '@/components/side-menu'
import { SideMenuProvider } from '@/components/side-menu/side-menu-provider'

const CHILD_MENUS = [{ label: 'Child one', value: 'child-1' }]

function renderParent() {
  return render(
    <SideMenuProvider>
      <SideMenu childMenus={CHILD_MENUS} value="parent">
        Parent item
      </SideMenu>
    </SideMenuProvider>,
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
    const { getByText } = render(
      <SideMenuProvider>
        <SideMenu value="overview">Overview</SideMenu>
      </SideMenuProvider>,
    )

    expect(getByText('Overview').closest('a')?.getAttribute('href')).toBe(
      '/documentation/overview',
    )
  })
})
