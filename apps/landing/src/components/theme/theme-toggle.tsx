'use client'

import { Button, setTheme, useTheme } from '@devup-ui/react'
import { ComponentProps } from 'react'

export function ThemeToggle({
  onClick: propOnClick,
  ...props
}: ComponentProps<typeof Button>) {
  const theme = useTheme() as 'light' | 'dark' | null
  return (
    <Button
      aria-label="Toggle color theme"
      bg="transparent"
      border="none"
      cursor="pointer"
      onClick={(e) => {
        propOnClick?.(e)
        const next = theme === 'light' ? 'dark' : 'light'
        // The theme swap replaces this button (LightThemeBoundary renders the
        // other icon). Swapping it synchronously would detach the target before
        // the document-level outside-click handlers (side sheet, search) run,
        // and they would read the click as outside their container. Deferring
        // the swap lets the click finish propagating first.
        setTimeout(() => setTheme(next), 0)
      }}
      p="0"
      styleOrder={1}
      {...props}
    />
  )
}
