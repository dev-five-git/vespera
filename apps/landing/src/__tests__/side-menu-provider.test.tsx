import { describe, expect, it } from 'bun:test'
import { render } from 'bun-test-env-dom'

import {
  SideMenuProvider,
  useSideMenu,
} from '@/components/side-menu/side-menu-provider'

function Probe() {
  const { selected } = useSideMenu()
  return (
    <span data-testid="selected">{selected === null ? 'null' : selected}</span>
  )
}

// `selected` is controlled whenever it is not `undefined`. A controlled `null`
// means "nothing selected" and must not fall back to the internal state.
describe('SideMenuProvider controlled selection', () => {
  it('uses the internal default when selected is undefined (uncontrolled)', () => {
    const { container } = render(
      <SideMenuProvider defaultSelected="intro">
        <Probe />
      </SideMenuProvider>,
    )
    expect(container.textContent).toBe('intro')
  })

  it('keeps null as the controlled selection instead of the internal state', () => {
    const { container } = render(
      <SideMenuProvider defaultSelected="intro" selected={null}>
        <Probe />
      </SideMenuProvider>,
    )
    expect(container.textContent).toBe('null')
  })

  it('uses a controlled string selection over the internal default', () => {
    const { container } = render(
      <SideMenuProvider defaultSelected="intro" selected="guide">
        <Probe />
      </SideMenuProvider>,
    )
    expect(container.textContent).toBe('guide')
  })
})
