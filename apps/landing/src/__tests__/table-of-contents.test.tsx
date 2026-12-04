import { afterEach, beforeEach, describe, expect, it } from 'bun:test'
import { act, render } from 'bun-test-env-dom'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import {
  TableOfContentsProvider,
  useTableOfContents,
} from '@/components/table-of-contents'

// Records each observer the provider creates so a test can fire a callback
// from an observer that a navigation has already replaced.
class FakeIntersectionObserver {
  static instances: FakeIntersectionObserver[] = []
  observed: Element[] = []
  disconnectCalls = 0
  constructor(readonly callback: IntersectionObserverCallback) {
    FakeIntersectionObserver.instances.push(this)
  }
  observe(element: Element) {
    this.observed.push(element)
  }
  unobserve(element: Element) {
    this.observed = this.observed.filter((el) => el !== element)
  }
  disconnect() {
    this.disconnectCalls++
    this.observed = []
  }
  takeRecords(): IntersectionObserverEntry[] {
    return []
  }
}

const realIntersectionObserver = globalThis.IntersectionObserver
let added: HTMLElement[] = []

beforeEach(() => {
  FakeIntersectionObserver.instances = []
  globalThis.IntersectionObserver =
    FakeIntersectionObserver as unknown as typeof IntersectionObserver
})

afterEach(() => {
  globalThis.IntersectionObserver = realIntersectionObserver
  for (const node of added) node.remove()
  added = []
})

function addHeading(id: string) {
  const wrap = document.createElement('div')
  wrap.className = 'markdown-body'
  const heading = document.createElement('h2')
  heading.id = id
  heading.textContent = id
  wrap.appendChild(heading)
  document.body.appendChild(wrap)
  added.push(wrap)
  return heading
}

function Values() {
  const { contents } = useTableOfContents()
  return (
    <span data-testid="contents">
      {contents.map((content) => content.value).join(',') || 'none'}
    </span>
  )
}

function tree(pathname: string) {
  return (
    <PathnameContext.Provider value={pathname}>
      <TableOfContentsProvider>
        <Values />
      </TableOfContentsProvider>
    </PathnameContext.Provider>
  )
}

function Highlight() {
  const { highlightedContent } = useTableOfContents()
  return (
    <span data-testid="highlight">{highlightedContent?.value ?? 'none'}</span>
  )
}

function treeWithHighlight(pathname: string) {
  return (
    <PathnameContext.Provider value={pathname}>
      <TableOfContentsProvider>
        <Values />
        <Highlight />
      </TableOfContentsProvider>
    </PathnameContext.Provider>
  )
}

function deliver(
  observer: FakeIntersectionObserver | undefined,
  target: Element,
  isIntersecting: boolean,
) {
  act(() => {
    observer?.callback(
      [{ target, isIntersecting } as unknown as IntersectionObserverEntry],
      observer as unknown as IntersectionObserver,
    )
  })
}

describe('TableOfContentsProvider across navigation', () => {
  it('disconnects the observer of the previous page', () => {
    addHeading('alpha-h')
    const { rerender } = render(tree('/a'))
    const first = FakeIntersectionObserver.instances.at(-1)
    expect(first?.disconnectCalls).toBe(0)

    rerender(tree('/b'))

    expect(first?.disconnectCalls).toBe(1)
  })

  it('does not show a heading from the previous page after a queued callback', () => {
    const alpha = addHeading('alpha-h')
    const { rerender, getByText } = render(tree('/a'))
    const first = FakeIntersectionObserver.instances.at(-1)

    alpha.parentElement?.remove()
    added = added.filter((node) => node !== alpha.parentElement)
    addHeading('beta-h')
    rerender(tree('/b'))

    act(() => {
      first?.callback(
        [
          {
            target: alpha,
            isIntersecting: true,
          } as unknown as IntersectionObserverEntry,
        ],
        first as unknown as IntersectionObserver,
      )
    })

    expect(getByText('none')).toBeTruthy()
  })

  it('lists and highlights a heading whose id a previous page also had', () => {
    const heading = addHeading('shared-h')
    const { rerender, getByTestId } = render(treeWithHighlight('/a'))
    const previous = FakeIntersectionObserver.instances.at(-1)

    rerender(treeWithHighlight('/b'))
    const current = FakeIntersectionObserver.instances.at(-1)
    expect(current).not.toBe(previous)

    // A callback queued on the replaced observer arrives after the navigation.
    deliver(previous, heading, true)
    deliver(current, heading, true)

    expect(getByTestId('contents').textContent?.trim()).toBe('shared-h')
    expect(getByTestId('highlight').textContent).toBe('shared-h')
  })

  it('keeps the current heading highlighted when a stale callback reports it leaving', () => {
    const heading = addHeading('shared-h')
    const { rerender, getByTestId } = render(treeWithHighlight('/a'))
    const previous = FakeIntersectionObserver.instances.at(-1)

    rerender(treeWithHighlight('/b'))
    const current = FakeIntersectionObserver.instances.at(-1)

    deliver(current, heading, true)
    expect(getByTestId('highlight').textContent).toBe('shared-h')

    deliver(previous, heading, false)
    expect(getByTestId('highlight').textContent).toBe('shared-h')
  })
})
