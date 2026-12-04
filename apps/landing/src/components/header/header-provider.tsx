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

// The header band is 68px tall; the observer watches the strip of viewport
// below it. That margin depends on the viewport height, so the observer is
// rebuilt whenever the height changes.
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
    return new IntersectionObserver(
      (entries) => {
        entries.some((entry) => entry.isIntersecting)
          ? setIsSentinelVisible(true)
          : setIsSentinelVisible(false)
      },
      {
        rootMargin: `-${HEADER_HEIGHT}px 0px -${viewportHeight - HEADER_HEIGHT}px 0px`,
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
