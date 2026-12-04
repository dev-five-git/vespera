'use client'

import { Box } from '@devup-ui/react'
import { ComponentPropsWithoutRef, useCallback } from 'react'

import { useHeader } from './header-provider'

export function HeaderSentinel(props: ComponentPropsWithoutRef<typeof Box>) {
  const { intersectionObserver } = useHeader()
  // Keyed on the observer only, so React does not detach and re-attach the
  // sentinel on every render (which would re-observe it each time).
  const observeRef = useCallback(
    (node: HTMLElement | null) => {
      if (!node || !intersectionObserver) return
      intersectionObserver.observe(node)
      return () => {
        intersectionObserver.unobserve(node)
      }
    },
    [intersectionObserver],
  )
  return <Box ref={observeRef} {...props} />
}
