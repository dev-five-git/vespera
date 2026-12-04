'use client'

import { usePathname } from 'next/navigation'
import { createContext, useContext, useEffect, useMemo, useState } from 'react'

export interface Content {
  label: string
  value: string
  pathname: string
}

// Entries whose element is in the document are ordered by DOM position; entries
// without one keep their relative order after them. The comparator only ever
// compares two elements, so the order stays consistent.
function sortContentsByDomOrder(items: Content[]): Content[] {
  if (items.length <= 1) return items
  const located: { content: Content; el: HTMLElement }[] = []
  const missing: Content[] = []
  for (const content of items) {
    const el = document.getElementById(content.value)
    if (el) located.push({ content, el })
    else missing.push(content)
  }
  located.sort((a, b) => {
    const bit = a.el.compareDocumentPosition(b.el)
    if (bit & Node.DOCUMENT_POSITION_FOLLOWING) return -1
    if (bit & Node.DOCUMENT_POSITION_PRECEDING) return 1
    return 0
  })
  return [...located.map(({ content }) => content), ...missing]
}

const TableOfContentsContext = createContext<{
  contents: Content[]
  setContents: (contents: Content[]) => void
  highlightedContent: Content | null
  intersectionObserver: IntersectionObserver | null
} | null>(null)

export function useTableOfContents() {
  const context = useContext(TableOfContentsContext)
  if (!context) {
    throw new Error(
      'useTableOfContents must be used within a TableOfContentsProvider',
    )
  }
  return context
}

export function TableOfContentsProvider({
  children,
}: {
  children: React.ReactNode
}) {
  const pathname = usePathname()
  const [contents, setContents] = useState<Content[]>([])
  const [intersectingContents, setIntersectingContents] = useState<Content[]>(
    [],
  )
  if (intersectingContents.some((content) => content.pathname !== pathname)) {
    setIntersectingContents((prev) =>
      prev.filter((content) => content.pathname === pathname),
    )
  }

  const highlightedContent = intersectingContents[0] ?? null

  // An observer replaced by a navigation can still have callbacks queued; those
  // entries carry the old pathname, so the render-time filters drop them.
  const io = useMemo(() => {
    if (typeof window === 'undefined') return null
    return new IntersectionObserver((entries) => {
      entries.forEach((entry) => {
        if (!(entry.target instanceof HTMLElement)) return
        const item = {
          label: entry.target.innerText ?? '',
          value: entry.target.id ?? '',
          pathname: pathname ?? '',
        }
        setContents((prev) =>
          prev.some(
            (content) =>
              content.value === item.value &&
              content.pathname === item.pathname,
          )
            ? prev
            : [...prev, item],
        )
        if (entry.isIntersecting) {
          setIntersectingContents((prev) =>
            sortContentsByDomOrder([...prev, item]),
          )
        } else {
          setIntersectingContents((prev) =>
            sortContentsByDomOrder(
              prev.filter(
                (content) =>
                  !(
                    content.value === item.value &&
                    content.pathname === item.pathname
                  ),
              ),
            ),
          )
        }
      })
    })
  }, [pathname])

  useEffect(() => {
    if (!io) return
    return () => {
      io.disconnect()
    }
  }, [io])

  useEffect(() => {
    if (!io) return
    const elements = document.querySelectorAll(
      '.markdown-body h2, .markdown-body h3, .markdown-body h4, .markdown-body h5, .markdown-body h6',
    )
    elements.forEach((element) => {
      io.observe(element)
    })
    return () => {
      elements.forEach((element) => {
        io.unobserve(element)
        setContents((prev) =>
          prev.filter(
            (content) =>
              !(content.value === element.id && content.pathname === pathname),
          ),
        )
      })
    }
  }, [io, pathname])

  // Entries from an earlier page can linger until their elements unmount, so
  // the list shown is filtered to the current pathname at render.
  const pageContents = useMemo(
    () => contents.filter((content) => content.pathname === pathname),
    [contents, pathname],
  )

  return (
    <TableOfContentsContext.Provider
      value={{
        contents: pageContents,
        setContents,
        highlightedContent,
        intersectionObserver: io,
      }}
    >
      {children}
    </TableOfContentsContext.Provider>
  )
}

export function TableOfContents() {}
