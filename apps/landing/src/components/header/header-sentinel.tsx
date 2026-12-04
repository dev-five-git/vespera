'use client'

import { Box } from '@devup-ui/react'
import { ComponentPropsWithoutRef, useCallback } from 'react'

import { useHeader } from './header-provider'

export function HeaderSentinel(props: ComponentPropsWithoutRef<typeof Box>) {
  const { forgetSentinel, intersectionObserver } = useHeader()
  // Keyed on the observer only, so React does not detach and re-attach the
  // sentinel on every render (which would re-observe it each time).
  const observeRef = useCallback(
    (node: HTMLElement | null) => {
      if (!node || !intersectionObserver) return
      intersectionObserver.observe(node)
      return () => {
        intersectionObserver.unobserve(node)
        // The provider drops its node here instead of trusting the last state.
        // Entries the observer already queued for this node can still arrive
        // after this call; the provider ignores those once the node has left
        // the document (see header-provider.tsx).
        forgetSentinel(node)
      }
    },
    [forgetSentinel, intersectionObserver],
  )
  return <Box ref={observeRef} {...props} />
}
