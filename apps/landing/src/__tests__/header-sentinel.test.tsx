import { afterEach, beforeEach, describe, expect, it } from 'bun:test'
import { act, render } from 'bun-test-env-dom'

import { HeaderProvider, useHeader } from '@/components/header/header-provider'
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

function Probe() {
  const { isSentinelVisible } = useHeader()
  return <span>{isSentinelVisible ? 'visible' : 'hidden'}</span>
}

function entry(target: Element, isIntersecting: boolean) {
  return { target, isIntersecting } as IntersectionObserverEntry
}

function fire(entries: IntersectionObserverEntry[]) {
  const observer = FakeIntersectionObserver.instances.at(-1)
  act(() => {
    observer?.callback(entries, observer as unknown as IntersectionObserver)
  })
}

describe('header sentinel visibility', () => {
  it('clears the visible state when an intersecting sentinel unmounts', () => {
    const app = (show: boolean) => (
      <SheetRouter>
        <HeaderProvider>
          <Probe />
          {show ? <HeaderSentinel /> : null}
        </HeaderProvider>
      </SheetRouter>
    )
    const { getByText, rerender } = render(app(true))
    const node = FakeIntersectionObserver.instances.at(-1)?.observed[0]
    expect(node).toBeTruthy()

    fire([entry(node as Element, true)])
    expect(getByText('visible')).toBeTruthy()

    rerender(app(false))
    expect(getByText('hidden')).toBeTruthy()
  })

  it('stays visible while another sentinel still intersects', () => {
    const { getByText } = render(
      <SheetRouter>
        <HeaderProvider>
          <Probe />
          <HeaderSentinel data-label="top" />
          <HeaderSentinel data-label="bottom" />
        </HeaderProvider>
      </SheetRouter>,
    )
    const [top, bottom] =
      FakeIntersectionObserver.instances.at(-1)?.observed ?? []

    fire([entry(top as Element, true), entry(bottom as Element, true)])
    expect(getByText('visible')).toBeTruthy()

    // Only the bottom sentinel leaves, in a batch without the top one.
    fire([entry(bottom as Element, false)])
    expect(getByText('visible')).toBeTruthy()

    fire([entry(top as Element, false)])
    expect(getByText('hidden')).toBeTruthy()
  })

  it('ignores a queued entry that arrives after its sentinel unmounted', () => {
    const app = (show: boolean) => (
      <SheetRouter>
        <HeaderProvider>
          <Probe />
          {show ? <HeaderSentinel /> : null}
        </HeaderProvider>
      </SheetRouter>
    )
    const { getByText, rerender } = render(app(true))
    const node = FakeIntersectionObserver.instances.at(-1)?.observed[0]
    expect(node).toBeTruthy()

    // The sentinel unmounts (unobserve + forget), then the observer delivers
    // an entry it had already queued for that node.
    rerender(app(false))
    expect(getByText('hidden')).toBeTruthy()
    fire([entry(node as Element, true)])

    expect(getByText('hidden')).toBeTruthy()
  })
})

describe('header sentinel across an observer rebuild', () => {
  it('keeps the visible state while the observer is rebuilt on resize', () => {
    const { getByText } = render(
      <SheetRouter>
        <HeaderProvider>
          <Probe />
          <HeaderSentinel />
        </HeaderProvider>
      </SheetRouter>,
    )
    const node = FakeIntersectionObserver.instances.at(-1)?.observed[0]
    expect(node).toBeTruthy()

    fire([entry(node as Element, true)])
    expect(getByText('visible')).toBeTruthy()

    // A height change rebuilds the observer. The old observer's cleanup must
    // not clear the sentinel state before the new observer reports.
    act(() => {
      window.innerHeight = 1000
      window.dispatchEvent(new Event('resize'))
    })
    const rebuilt = FakeIntersectionObserver.instances.at(-1)
    expect(rebuilt?.observed).toContain(node as Element)
    expect(getByText('visible')).toBeTruthy()

    // The rebuilt observer then reports the sentinel leaving.
    fire([entry(node as Element, false)])
    expect(getByText('hidden')).toBeTruthy()
  })
})
