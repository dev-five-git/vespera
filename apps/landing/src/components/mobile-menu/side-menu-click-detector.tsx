'use client'
import { VStack } from '@devup-ui/react'
import { ComponentProps, MouseEvent } from 'react'

import { useSheet } from '../sheet'

export function SideMenuClickDetector({
  onClick: propOnClick,
  ...props
}: ComponentProps<typeof VStack>) {
  const { setIsOpen } = useSheet()
  const handleClick = (e: MouseEvent<HTMLDivElement>) => {
    // A caller's onClick runs alongside the link check, not instead of it.
    propOnClick?.(e)
    if (!(e.target instanceof HTMLElement)) return
    // Only a link to a page of this site closes the sheet: the expandable
    // parents are buttons, and the community links open a tab of their own.
    if (e.target.closest('a:not([target])')) setIsOpen(false)
  }
  return <VStack {...props} onClick={handleClick} />
}
