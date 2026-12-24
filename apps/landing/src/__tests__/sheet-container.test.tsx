import { afterEach, describe, expect, it } from 'bun:test'
import { fireEvent, render, waitFor } from 'bun-test-env-dom'

import { ContainerAnimator } from '@/components/sheet/container-animator'

const realCheckVisibility = Element.prototype.checkVisibility
const realGetClientRects = Element.prototype.getClientRects

afterEach(() => {
  Element.prototype.checkVisibility = realCheckVisibility
  Element.prototype.getClientRects = realGetClientRects
  document.body.style.removeProperty('overflow')
})

describe('ContainerAnimator ref', () => {
  it('runs the caller ref cleanup when the container unmounts', () => {
    const attached = new Set<HTMLElement>()
    const ref = (el: HTMLDivElement | null) => {
      if (!el) return
      attached.add(el)
      return () => {
        attached.delete(el)
      }
    }

    const { unmount } = render(
      <ContainerAnimator ref={ref} isOpen setIsOpen={() => {}} />,
    )
    expect(attached.size).toBe(1)

    unmount()
    expect(attached.size).toBe(0)
  })

  it('calls a plain callback ref with null on unmount', () => {
    const calls: (HTMLDivElement | null)[] = []
    const ref = (el: HTMLDivElement | null) => {
      calls.push(el)
    }

    const { unmount } = render(
      <ContainerAnimator ref={ref} isOpen setIsOpen={() => {}} />,
    )
    unmount()

    expect(calls.at(-1)).toBeNull()
  })

  it('renders and tracks the container when checkVisibility is unsupported', async () => {
    // Safari < 17.4 and Firefox < 106 have no Element.checkVisibility; the
    // fallback treats a node with a client rect as visible.
    Element.prototype.checkVisibility = undefined as unknown as () => boolean
    Element.prototype.getClientRects = (() =>
      [{}] as unknown as DOMRectList) as () => DOMRectList

    let closed = 0
    const { getByLabelText } = render(
      <ContainerAnimator
        aria-label="side-bar"
        isOpen
        setIsOpen={() => {
          closed++
        }}
      >
        <p>inside</p>
      </ContainerAnimator>,
    )
    expect(getByLabelText('side-bar')).toBeTruthy()

    // The outside-click listener attaches after the opening click has
    // finished, so let that task end first, as a user's later click would.
    await new Promise((resolve) => setTimeout(resolve, 0))
    // The container is tracked, so a click outside it closes the sheet.
    fireEvent.click(document.body)
    await waitFor(() => expect(closed).toBe(1))
  })
})

describe('ContainerAnimator body scroll lock', () => {
  it('locks the page scroll while open', () => {
    render(<ContainerAnimator isOpen setIsOpen={() => {}} />)
    expect(document.body.style.overflow).toBe('hidden')
  })

  it('releases the page scroll when unmounted while open', () => {
    const { unmount } = render(
      <ContainerAnimator isOpen setIsOpen={() => {}} />,
    )
    expect(document.body.style.overflow).toBe('hidden')

    unmount()
    expect(document.body.style.overflow).toBe('')
  })
})

describe('ContainerAnimator scroll lock across sheets', () => {
  // Two sheets, one state update: the opening sheet comes first in the tree so
  // its setup runs before the closing sheet's effects.
  function Sheets({ route }: { route: 'a' | 'b' | null }) {
    return (
      <>
        <ContainerAnimator isOpen={route === 'b'} setIsOpen={() => {}}>
          <p>b</p>
        </ContainerAnimator>
        <ContainerAnimator isOpen={route === 'a'} setIsOpen={() => {}}>
          <p>a</p>
        </ContainerAnimator>
      </>
    )
  }

  it('keeps the page locked when one sheet closes as another opens in the same commit', () => {
    const { rerender } = render(<Sheets route="a" />)
    expect(document.body.style.overflow).toBe('hidden')

    rerender(<Sheets route="b" />)
    expect(document.body.style.overflow).toBe('hidden')
  })

  it('releases the page scroll once every sheet has closed', () => {
    const { rerender } = render(<Sheets route="a" />)
    rerender(<Sheets route="b" />)
    expect(document.body.style.overflow).toBe('hidden')

    rerender(<Sheets route={null} />)
    expect(document.body.style.overflow).toBe('')
  })
})

describe('ContainerAnimator animation end', () => {
  it('ignores an animationend bubbling up from a descendant', () => {
    const { getByLabelText, queryByLabelText, rerender } = render(
      <ContainerAnimator aria-label="side-bar" isOpen setIsOpen={() => {}}>
        <p>inside</p>
      </ContainerAnimator>,
    )
    // The container's own open animation ends, so the sheet is open.
    fireEvent(
      getByLabelText('side-bar'),
      new Event('animationend', { bubbles: true }),
    )

    // Closing: the sheet stays mounted until its own close animation ends.
    rerender(
      <ContainerAnimator
        aria-label="side-bar"
        isOpen={false}
        setIsOpen={() => {}}
      >
        <p>inside</p>
      </ContainerAnimator>,
    )
    fireEvent(
      getByLabelText('side-bar').querySelector('p') as HTMLElement,
      new Event('animationend', { bubbles: true }),
    )
    expect(queryByLabelText('side-bar')).toBeTruthy()

    fireEvent(
      getByLabelText('side-bar'),
      new Event('animationend', { bubbles: true }),
    )
    expect(queryByLabelText('side-bar')).toBeNull()
  })
})

describe('ContainerAnimator close during open', () => {
  it('keeps the sheet mounted for its close animation when closed before the open animation ends', () => {
    const { getByLabelText, queryByLabelText, rerender } = render(
      <ContainerAnimator aria-label="side-bar" isOpen setIsOpen={() => {}}>
        <p>inside</p>
      </ContainerAnimator>,
    )
    // Closed while the open animation is still running (no animationend yet).
    rerender(
      <ContainerAnimator
        aria-label="side-bar"
        isOpen={false}
        setIsOpen={() => {}}
      >
        <p>inside</p>
      </ContainerAnimator>,
    )
    expect(getByLabelText('side-bar')).toBeTruthy()

    // The close animation ends, so the sheet unmounts.
    fireEvent(
      getByLabelText('side-bar'),
      new Event('animationend', { bubbles: true }),
    )
    expect(queryByLabelText('side-bar')).toBeNull()
  })
})
