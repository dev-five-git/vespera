'use client'
import { Input } from '@devup-ui/components'
import { Box, css } from '@devup-ui/react'
import { ComponentProps } from 'react'

import { composeRefs } from '../compose-refs'
import { useSearchContext } from './provider'

// The context owns the query and the dimmed state. onChange / onClick /
// value therefore stay after the caller's spread: a caller's handler is
// composed with the context update, never replaces it. The same goes for
// ref: a caller's ref is composed with the outside-click registration.
export function Search({
  ref: refProp,
  onChange: propOnChange,
  onClick: propOnClick,
  ...props
}: ComponentProps<typeof Input>) {
  const { value, setValue, setDimmed, insideClickRefs } = useSearchContext()
  return (
    <Input
      ref={composeRefs(refProp, (el: HTMLElement | null) => {
        if (!el) return
        insideClickRefs.current.add(el)
        return () => {
          insideClickRefs.current.delete(el)
        }
      })}
      classNames={{
        container: css({ flex: '1' }),
        input: css({
          w: '100%',
          pl: '48px',
          py: '8px',
          pr: '16px',
          selectors: {
            '&:focus': {
              backgroundColor: 'var(--vesperaBg)',
            },
          },
        }),
      }}
      colors={{
        primary: 'var(--vesperaPrimary)',
        primaryFocus: 'var(--vesperaPrimary)',
        border: 'var(--border)',
      }}
      icon={
        <Box
          aspectRatio="1"
          bg="$border"
          boxSize="20px"
          maskImage="url(/icons/search.svg)"
          maskPos="center"
          maskRepeat="no-repeat"
          maskSize="contain"
        />
      }
      name="search"
      placeholder="Search documentation"
      typography="caption"
      {...props}
      onChange={(e) => {
        propOnChange?.(e)
        setValue(e.target.value)
        // A reader who tabs to the field never clicks it.
        setDimmed(true)
      }}
      onClick={(e) => {
        propOnClick?.(e)
        setDimmed(true)
      }}
      value={value}
    />
  )
}
