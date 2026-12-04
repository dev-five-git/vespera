'use client'

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from 'react'

import { useSheetRouter } from '../sheet/router'

const HeaderContext = createContext<{
  menuOpen: boolean
  setMenuOpen: (menuOpen: boolean) => void
  transparent: boolean
  isSentinelVisible: boolean
  forgetSentinel: (node: Element) => void
  intersectionObserver: IntersectionObserver | null
} | null>(null)

export function useHeader() {
  const context = useContext(HeaderContext)
  if (!context) {
    throw new Error('useHeader must be used within a HeaderProvider')
  }
  return context
}

// The header band is 68px tall. The observer's root is therefore a zero-height
// line at y = HEADER_HEIGHT (the header band's bottom edge): the top margin
// insets the root by the header height, and the bottom margin insets it from
// the bottom of the viewport up to that same line. A sentinel counts as
// intersecting when it crosses that line. The bottom margin depends on the
// viewport height, so the observer is rebuilt whenever the height changes.
const HEADER_HEIGHT = 68

export function HeaderProvider({ children }: { children: React.ReactNode }) {
  const { route } = useSheetRouter()
  const [menuOpen, setMenuOpen] = useState(false)
  const transparent = route !== 'mobile-menu'
  // The sentinel nodes that currently intersect the header line. One boolean
  // cannot track batched entries: a sentinel leaving must not hide the header
  // while another one still intersects, and a sentinel that unmounts while
  // intersecting must not leave the header stuck in its scrolled-past state.
  const [intersectingSentinels] = useState(() => new Set<Element>())
  const [isSentinelVisible, setIsSentinelVisible] = useState(false)
  const [viewportHeight, setViewportHeight] = useState<number | null>(() =>
    typeof window === 'undefined' ? null : window.innerHeight,
  )

  useEffect(() => {
    const syncViewportHeight = () => setViewportHeight(window.innerHeight)
    window.addEventListener('resize', syncViewportHeight)
    return () => {
      window.removeEventListener('resize', syncViewportHeight)
    }
  }, [])

  // The observer callback records each sentinel's state; sentinels drop their
  // node through `forgetSentinel` when they detach.
  const intersectionObserver = useMemo(() => {
    if (viewportHeight === null) return null
    // A viewport shorter than the header would make the bottom margin negative,
    // which the IntersectionObserver constructor rejects (it throws a SyntaxError
    // during render), so clamp it at zero.
    const bottomInset = Math.max(viewportHeight - HEADER_HEIGHT, 0)
    return new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          // An entry queued before unobserve() still reaches this callback (the
          // spec does not purge queued entries), so a sentinel that has since
          // left the document is dropped here instead of being re-added.
          if (!entry.target.isConnected) {
            intersectingSentinels.delete(entry.target)
            continue
          }
          if (entry.isIntersecting) intersectingSentinels.add(entry.target)
          else intersectingSentinels.delete(entry.target)
        }
        setIsSentinelVisible(intersectingSentinels.size > 0)
      },
      {
        rootMargin: `-${HEADER_HEIGHT}px 0px -${bottomInset}px 0px`,
      },
    )
  }, [viewportHeight, intersectingSentinels])

  useEffect(() => {
    return () => {
      intersectionObserver?.disconnect()
    }
  }, [intersectionObserver])

  const forgetSentinel = useCallback(
    (node: Element) => {
      if (!intersectingSentinels.delete(node)) return
      setIsSentinelVisible(intersectingSentinels.size > 0)
    },
    [intersectingSentinels],
  )

  return (
    <HeaderContext.Provider
      value={{
        menuOpen,
        setMenuOpen,
        transparent,
        isSentinelVisible: isSentinelVisible && transparent,
        forgetSentinel,
        intersectionObserver,
      }}
    >
      {children}
    </HeaderContext.Provider>
  )
}
