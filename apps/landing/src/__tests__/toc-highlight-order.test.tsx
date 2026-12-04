import { afterEach, beforeEach, describe, expect, it } from 'bun:test'
import { act, render } from 'bun-test-env-dom'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import {
  TableOfContentsProvider,
  useTableOfContents,
} from '@/components/table-of-contents'

// Records each observer the provider creates so the test can deliver entries.
class FakeIntersectionObserver {
  static instances: FakeIntersectionObserver[] = []
  constructor(readonly callback: IntersectionObserverCallback) {
    FakeIntersectionObserver.instances.push(this)
  }
  observe() {}
  unobserve() {}
  disconnect() {}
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

function Highlight() {
  const { highlightedContent } = useTableOfContents()
  return (
    <span data-testid="highlight">{highlightedContent?.value ?? 'none'}</span>
  )
}

function entry(target: Element) {
  return {
    target,
    isIntersecting: true,
  } as unknown as IntersectionObserverEntry
}

describe('TableOfContentsProvider highlight order', () => {
  it('highlights the first heading in DOM order even when an entry without an element arrives between', () => {
    // Document order is first-h, then second-h.
    const first = addHeading('first-h')
    const second = addHeading('second-h')
    // Not attached to the document, so it has no DOM position.
    const ghost = document.createElement('h2')
    ghost.id = 'ghost-h'

    const { getByTestId } = render(
      <PathnameContext.Provider value="/a">
        <TableOfContentsProvider>
          <Highlight />
        </TableOfContentsProvider>
      </PathnameContext.Provider>,
    )
    const observer = FakeIntersectionObserver.instances.at(-1)
    const deliver = (entries: IntersectionObserverEntry[]) =>
      act(() => {
        observer?.callback(entries, observer as unknown as IntersectionObserver)
      })

    deliver([entry(second), entry(ghost)])
    deliver([entry(first)])

    expect(getByTestId('highlight').textContent).toBe('first-h')
  })
})
