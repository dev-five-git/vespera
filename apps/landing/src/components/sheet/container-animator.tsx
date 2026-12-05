'use client'
import { Box, css } from '@devup-ui/react'
import clsx from 'clsx'
import {
  ComponentProps,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'

import * as keyframes from './keyframes'

const positions = {
  left: css({
    styleOrder: 1,
    top: 0,
    bottom: 0,
    left: 0,
    borderTopRightRadius: '20px',
    borderBottomRightRadius: '20px',
    transform: 'translateX(-100%)',
    boxShadow: '8px 12px 24px 0 #0000001A',
  }),
  right: css({
    styleOrder: 1,
    top: 0,
    bottom: 0,
    right: 0,
    borderTopLeftRadius: '20px',
    borderBottomLeftRadius: '20px',
    transform: 'translateX(100%)',
    boxShadow: '-8px 12px 24px 0 #0000001A',
  }),
  top: css({
    styleOrder: 1,
    left: 0,
    right: 0,
    top: 0,
    borderBottomLeftRadius: '20px',
    borderBottomRightRadius: '20px',
    transform: 'translateY(-100%)',
    boxShadow: '0px 8px 24px 0 #0000001A',
  }),
  bottom: css({
    styleOrder: 1,
    left: 0,
    right: 0,
    bottom: 0,
    borderTopLeftRadius: '20px',
    borderTopRightRadius: '20px',
    transform: 'translateY(100%)',
    boxShadow: '0px -8px 24px 0 #0000001A',
  }),
}
export function ContainerAnimator({
  position = 'right',
  className,
  isOpen,
  setIsOpen,
  ref: refProp,
  onAnimationEnd: propOnAnimationEnd,
  isInsideClick,
  ...props
}: ComponentProps<typeof Box> & {
  position?: 'left' | 'right' | 'top' | 'bottom'
  isOpen: boolean
  setIsOpen: (isOpen: boolean) => void
  // Targets that belong to this sheet even though they are not its DOM
  // children (e.g. a results panel rendered beside it). A click on one of them
  // is not an outside click.
  isInsideClick?: (target: Node) => boolean
}) {
  const ref = useRef<HTMLDivElement>(null)
  const [innerOpen, setInnerOpen] = useState(false)
  // Mark the sheet mounted as soon as it starts opening. Otherwise closing it
  // during the open animation unmounts it at once, and the close animation
  // never plays. animationend turns innerOpen back off after the close. This
  // is set while rendering (React's pattern for state derived from a prop), so
  // the sheet is never rendered closed for a frame.
  if (isOpen && !innerOpen) setInnerOpen(true)
  const render = isOpen || innerOpen

  // The outside-click listener reads the latest `setIsOpen` / `isInsideClick`
  // through these refs instead of depending on them. Callers pass inline
  // functions, so a new one on every parent render would otherwise detach and
  // re-attach the listener mid-dispatch: a click that an earlier document
  // listener caused to re-render the parent would then miss this one and leave
  // the sheet open.
  const setIsOpenRef = useRef(setIsOpen)
  const isInsideClickRef = useRef(isInsideClick)
  useLayoutEffect(() => {
    setIsOpenRef.current = setIsOpen
    isInsideClickRef.current = isInsideClick
  })

  useEffect(() => {
    if (!isOpen) return
    function handleOutsideClick(event: MouseEvent) {
      const target = event.target as Node
      if (
        ref.current &&
        !ref.current.contains(target) &&
        !isInsideClickRef.current?.(target)
      ) {
        setIsOpenRef.current(false)
      }
    }
    // The click that opened the sheet can still be dispatching when this
    // effect runs (React flushes it before the event reaches `document`), so
    // the listener is only attached once that click has finished.
    let attach: ReturnType<typeof setTimeout> | undefined = setTimeout(() => {
      attach = undefined
      document.addEventListener('click', handleOutsideClick)
    }, 0)
    return () => {
      if (attach !== undefined) clearTimeout(attach)
      document.removeEventListener('click', handleOutsideClick)
    }
  }, [isOpen])

  // Only the open effect touches the page scroll. Its cleanup (close, or unmount
  // while open) releases the lock; React runs every cleanup of a commit before
  // any setup, so a sheet opening in the same commit (a route switch from one
  // sheet to another) sets the lock after it is released. A closed branch that
  // also removed the lock would run after that setup and unlock the page under
  // the open sheet.
  useEffect(() => {
    if (!isOpen) return
    document.body.style.setProperty('overflow', 'hidden')
    return () => {
      document.body.style.removeProperty('overflow')
    }
  }, [isOpen])

  // Element.checkVisibility is missing in older browsers (Safari < 17.4,
  // Firefox < 106); fall back to "has at least one client rect".
  const isVisible = (node: HTMLDivElement | null) => {
    if (!node) return false
    if (typeof node.checkVisibility === 'function') {
      return node.checkVisibility()
    }
    return node.getClientRects().length > 0
  }

  const animationName = {
    left: { open: keyframes.leftOpen, close: keyframes.leftClose },
    right: { open: keyframes.rightOpen, close: keyframes.rightClose },
    top: { open: keyframes.topOpen, close: keyframes.topClose },
    bottom: { open: keyframes.bottomOpen, close: keyframes.bottomClose },
  }[position as keyof typeof positions][isOpen ? 'open' : 'close']

  return (
    render && (
      <Box
        ref={(node) => {
          // A callback ref that returns a cleanup stops React from calling it
          // with null on unmount, so the cleanup has to forward the detach
          // itself: to refProp's own cleanup, or to refProp(null) when it has
          // none (what React would have done).
          let propCleanup: (() => void) | void = undefined
          if (refProp) {
            if (typeof refProp === 'function') {
              propCleanup = refProp(node)
            } else {
              refProp.current = node
            }
          }
          const visible = isVisible(node)
          if (visible) ref.current = node
          return () => {
            if (typeof propCleanup === 'function') {
              propCleanup()
            } else if (typeof refProp === 'function') {
              refProp(null)
            } else if (refProp) {
              refProp.current = null
            }
            if (visible) ref.current = null
          }
        }}
        animationDuration="0.3s"
        animationFillMode="forwards"
        animationName={animationName}
        animationTimingFunction="ease-in-out"
        aria-label="side-bar"
        bg="$containerBackground"
        className={clsx(
          positions[position as keyof typeof positions],
          className,
        )}
        onAnimationEnd={(event) => {
          propOnAnimationEnd?.(event)
          // animationend bubbles from animated descendants; only the
          // container's own animation may end the sheet's open / close state.
          if (event.target === event.currentTarget) setInnerOpen(isOpen)
        }}
        pos="fixed"
        styleOrder={1}
        w={['100%', null, null, null, 'unset']}
        zIndex={100}
        {...props}
      />
    )
  )
}

export { ContainerAnimator as SheetContainerAnimator }
