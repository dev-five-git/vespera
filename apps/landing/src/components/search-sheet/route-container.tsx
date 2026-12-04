'use client'
import { ComponentProps } from 'react'

import { composeRefs } from '@/components/compose-refs'
import { useSearchContext } from '@/components/search/provider'
import { SheetRouteContainer } from '@/components/sheet/router'

export function RouteContainer({
  ref: refProp,
  ...props
}: ComponentProps<typeof SheetRouteContainer>) {
  const { insideClickRefs } = useSearchContext()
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
    />
  )
}

export { RouteContainer as SearchSheetRouteContainer }
