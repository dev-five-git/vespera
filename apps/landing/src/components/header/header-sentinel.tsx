'use client'

import { Box } from '@devup-ui/react'
import { ComponentPropsWithoutRef, useCallback } from 'react'

import { useHeader } from './header-provider'

export function HeaderSentinel(props: ComponentPropsWithoutRef<typeof Box>) {
  const { observeSentinel, unobserveSentinel } = useHeader()
  // Keyed on the provider's stable callbacks, so React does not detach and
  // re-attach the sentinel on every render or on an observer rebuild.
  const observeRef = useCallback(
    (node: HTMLElement | null) => {
      if (!node) return
      observeSentinel(node)
      return () => {
        unobserveSentinel(node)
      }
    },
    [observeSentinel, unobserveSentinel],
  )
  return <Box ref={observeRef} {...props} />
}
