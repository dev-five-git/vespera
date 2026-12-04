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

describe('SideMenu collapsed children', () => {
  it('marks the collapsed child region inert so its links are not focusable', () => {
    const { getByText } = renderParent()

    const region = getByText('Child one').closest('[inert]')
    expect(region).not.toBeNull()
    expect(region?.hasAttribute('inert')).toBe(true)
  })

  it('removes inert from the child region once expanded', () => {
    const { getByText, container } = renderParent()
    const button = container.querySelector('button')
    if (!button) throw new Error('parent item is not a button')

    fireEvent.click(button)

    expect(getByText('Child one').closest('[inert]')).toBeNull()
  })

  it('points aria-controls at the child region id', () => {
    const { getByText, container } = renderParent()
    const button = container.querySelector('button')
    if (!button) throw new Error('parent item is not a button')

    const controls = button.getAttribute('aria-controls')
    expect(controls).toBeTruthy()
    const region = container.querySelector(`[id="${controls}"]`)
    expect(region).not.toBeNull()
    expect(region?.contains(getByText('Child one'))).toBe(true)
  })
})
