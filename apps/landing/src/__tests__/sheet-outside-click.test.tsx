import { afterEach, describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import { ContainerAnimator } from '@/components/sheet/container-animator'

const realCheckVisibility = Element.prototype.checkVisibility
const realGetClientRects = Element.prototype.getClientRects

afterEach(() => {
  Element.prototype.checkVisibility = realCheckVisibility
  Element.prototype.getClientRects = realGetClientRects
  document.body.style.removeProperty('overflow')
})

// Without checkVisibility the sheet node counts as visible through its client
// rects, so the outside-click handler has a node to test the target against.
function useClientRectVisibility() {
  Element.prototype.checkVisibility = undefined as unknown as () => boolean
  Element.prototype.getClientRects = (() =>
    [{}] as unknown as DOMRectList) as () => DOMRectList
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

describe('ContainerAnimator outside click', () => {
  it('does not treat the click that opened the sheet as an outside click', async () => {
    useClientRectVisibility()
    const calls: boolean[] = []
    const setIsOpen = (next: boolean) => {
      calls.push(next)
    }
    const { rerender } = render(
      <ContainerAnimator isOpen={false} setIsOpen={setIsOpen}>
        <p>inside</p>
      </ContainerAnimator>,
    )
    rerender(
      <ContainerAnimator isOpen setIsOpen={setIsOpen}>
        <p>inside</p>
      </ContainerAnimator>,
    )

    // The opening click is still dispatching when the effect runs, so a click
    // reaching document right after the open must not close the sheet.
    document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    expect(calls).toEqual([])

    // Once the opening click has finished, an outside click closes the sheet.
    await tick()
    document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    expect(calls).toEqual([false])
  })

  it('does not close on a click inside the sheet', async () => {
    useClientRectVisibility()
    const calls: boolean[] = []
    const { getByText } = render(
      <ContainerAnimator isOpen setIsOpen={(next) => calls.push(next)}>
        <p>inside</p>
      </ContainerAnimator>,
    )
    await tick()

    fireEvent.click(getByText('inside'))

    expect(calls).toEqual([])
  })

  it('does not close on a click inside a target the caller counts as inside', async () => {
    useClientRectVisibility()
    const calls: boolean[] = []
    // A results panel rendered beside the sheet, not inside it.
    const panel = document.createElement('div')
    const hit = document.createElement('p')
    panel.appendChild(hit)
    document.body.appendChild(panel)
    try {
      render(
        <ContainerAnimator
          isInsideClick={(target) => panel.contains(target)}
          isOpen
          setIsOpen={(next) => calls.push(next)}
        >
          <p>inside</p>
        </ContainerAnimator>,
      )
      await tick()

      hit.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      expect(calls).toEqual([])

      // Any other outside click still closes the sheet.
      document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      expect(calls).toEqual([false])
    } finally {
      panel.remove()
    }
  })
})
