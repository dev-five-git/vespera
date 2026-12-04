'use client'
import { css } from '@devup-ui/react'
import clsx from 'clsx'
import { ComponentProps } from 'react'

import { GnbIcon } from './gnb-icon'
import { useHeader } from './header-provider'

export function HeaderGnbIcon({
  className,
  ...props
}: ComponentProps<typeof GnbIcon>) {
  const { isSentinelVisible } = useHeader()

  // A caller's className is added to the header's colour class, not in place
  // of it (a spread after the className would drop the sentinel colour).
  return (
    <GnbIcon
      {...props}
      className={clsx(
        css({ bg: isSentinelVisible ? '#FAFAFA' : '$title' }),
        className,
      )}
    />
  )
}
