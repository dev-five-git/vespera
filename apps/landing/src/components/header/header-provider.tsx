'use client'

import { createContext, useContext, useEffect, useMemo, useState } from 'react'

import { useSheetRouter } from '../sheet/router'

const HeaderContext = createContext<{
  menuOpen: boolean
  setMenuOpen: (menuOpen: boolean) => void
  transparent: boolean
  isSentinelVisible: boolean
  setIsSentinelVisible: (isSentinelVisible: boolean) => void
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

  // Only the IntersectionObserver callback owns `isSentinelVisible`; the
  // sentinels just observe and unobserve their own nodes.
  const intersectionObserver = useMemo(() => {
    if (viewportHeight === null) return null
    // A viewport shorter than the header would make the bottom margin negative,
    // which the IntersectionObserver constructor rejects (it throws a SyntaxError
    // during render), so clamp it at zero.
    const bottomInset = Math.max(viewportHeight - HEADER_HEIGHT, 0)
    return new IntersectionObserver(
      (entries) => {
        entries.some((entry) => entry.isIntersecting)
          ? setIsSentinelVisible(true)
          : setIsSentinelVisible(false)
      },
      {
        rootMargin: `-${HEADER_HEIGHT}px 0px -${bottomInset}px 0px`,
      },
    )
  }, [viewportHeight])

  useEffect(() => {
    return () => {
      intersectionObserver?.disconnect()
    }
  }, [intersectionObserver])

  return (
    <HeaderContext.Provider
      value={{
        menuOpen,
        setMenuOpen,
        transparent,
        isSentinelVisible: isSentinelVisible && transparent,
        setIsSentinelVisible,
        intersectionObserver,
      }}
    >
      {children}
    </HeaderContext.Provider>
  )
}
