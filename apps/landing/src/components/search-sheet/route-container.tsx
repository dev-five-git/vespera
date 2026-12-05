'use client'
import { ComponentProps, useCallback } from 'react'

import { composeRefs } from '@/components/compose-refs'
import { useSearchContext } from '@/components/search/provider'
import { SheetRouteContainer } from '@/components/sheet/router'

export function RouteContainer({
  ref: refProp,
  isInsideClick: propIsInsideClick,
  ...props
}: ComponentProps<typeof SheetRouteContainer>) {
  const { insideClickRefs } = useSearchContext()
  // Clicks on the results (also in insideClickRefs) are not outside clicks, so
  // they must not close the sheet either: the results sit beside it, not in it.
  // A caller's isInsideClick is composed with that check, not substituted for it.
  const isInsideClick = useCallback(
    (target: Node) =>
      Array.from(insideClickRefs.current).some((el) => el.contains(target)) ||
      (propIsInsideClick?.(target) ?? false),
    [insideClickRefs, propIsInsideClick],
  )
  return (
    <SheetRouteContainer
      ref={composeRefs(refProp, (el: HTMLElement | null) => {
        if (!el) return
        insideClickRefs.current.add(el)
        return () => {
          insideClickRefs.current.delete(el)
        }
      })}
      {...props}
      isInsideClick={isInsideClick}
    />
  )
}

export { RouteContainer as SearchSheetRouteContainer }
