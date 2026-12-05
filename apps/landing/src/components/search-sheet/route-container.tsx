'use client'
import { ComponentProps, useCallback } from 'react'

import { composeRefs } from '@/components/compose-refs'
import { useSearchContext } from '@/components/search/provider'
import { SheetRouteContainer } from '@/components/sheet/router'

export function RouteContainer({
  ref: refProp,
  ...props
}: ComponentProps<typeof SheetRouteContainer>) {
  const { insideClickRefs } = useSearchContext()
  // Clicks on the results (also in insideClickRefs) are not outside clicks, so
  // they must not close the sheet either: the results sit beside it, not in it.
  const isInsideClick = useCallback(
    (target: Node) =>
      Array.from(insideClickRefs.current).some((el) => el.contains(target)),
    [insideClickRefs],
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
      isInsideClick={isInsideClick}
      {...props}
    />
  )
}

export { RouteContainer as SearchSheetRouteContainer }
