import { afterEach, beforeEach, describe, expect, it } from 'bun:test'
import { act, render } from 'bun-test-env-dom'

import { HeaderProvider } from '@/components/header/header-provider'
import { HeaderSentinel } from '@/components/header/header-sentinel'
import { SheetRouter } from '@/components/sheet/router'

// Records every observer the provider creates so the tests can see how often
// the sentinels were observed, unobserved, and rebuilt.
class FakeIntersectionObserver {
  static instances: FakeIntersectionObserver[] = []
  observeCalls = 0
  unobserveCalls = 0
  observed: Element[] = []
  constructor(
    readonly callback: IntersectionObserverCallback,
    readonly options?: IntersectionObserverInit,
  ) {
    FakeIntersectionObserver.instances.push(this)
  }
  observe(element: Element) {
    this.observeCalls++
    this.observed.push(element)
  }
  unobserve(element: Element) {
    this.unobserveCalls++
    this.observed = this.observed.filter((el) => el !== element)
  }
  disconnect() {
    this.observed = []
  }
  takeRecords(): IntersectionObserverEntry[] {
    return []
  }
}

const realIntersectionObserver = globalThis.IntersectionObserver
const realInnerHeight = window.innerHeight

beforeEach(() => {
  FakeIntersectionObserver.instances = []
  globalThis.IntersectionObserver =
    FakeIntersectionObserver as unknown as typeof IntersectionObserver
})

afterEach(() => {
  globalThis.IntersectionObserver = realIntersectionObserver
  window.innerHeight = realInnerHeight
})

function tree(label: string) {
  return (
    <SheetRouter>
      <HeaderProvider>
        <HeaderSentinel data-label={label} />
      </HeaderProvider>
    </SheetRouter>
  )
}

describe('HeaderSentinel', () => {
  it('observes its node once and does not re-observe on re-render', () => {
    const { rerender } = render(tree('first'))
    rerender(tree('second'))

    const observer = FakeIntersectionObserver.instances.at(-1)
    expect(observer).toBeTruthy()
    expect(observer?.observeCalls).toBe(1)
    expect(observer?.unobserveCalls).toBe(0)
  })

  it('rebuilds the observer with the new viewport height on resize', () => {
    render(tree('only'))
    const before = FakeIntersectionObserver.instances.length

    act(() => {
      window.innerHeight = 1000
      window.dispatchEvent(new Event('resize'))
    })

    expect(FakeIntersectionObserver.instances.length).toBeGreaterThan(before)
    const latest = FakeIntersectionObserver.instances.at(-1)
    expect(latest?.options?.rootMargin).toBe('-68px 0px -932px 0px')
  })

  it('clamps the bottom margin when the viewport is shorter than the header', () => {
    window.innerHeight = 60

    expect(() => render(tree('short'))).not.toThrow()
    const latest = FakeIntersectionObserver.instances.at(-1)
    expect(latest?.options?.rootMargin).toBe('-68px 0px -0px 0px')
    expect(latest?.options?.rootMargin).not.toContain('--')
  })
})
