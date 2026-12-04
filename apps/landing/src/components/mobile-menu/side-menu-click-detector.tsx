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
    // A caller's onClick runs alongside the leaf-item check, not instead of it.
    propOnClick?.(e)
    if (!(e.target instanceof HTMLElement)) return
    const sideMenuElement = e.target.closest('a[aria-label="side menu"]')
    if (!sideMenuElement || sideMenuElement?.getAttribute('aria-expanded'))
      return
    setIsOpen(false)
  }
  return <VStack {...props} onClick={handleClick} />
}
