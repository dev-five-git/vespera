'use client'
import { useEffect, useState } from 'react'

import { parseMarkdownToText } from './parse'

export function MarkdownParser({
  markdown,
  render,
}: {
  markdown: string
  render?: (content: string) => React.ReactNode
}) {
  // The parsed text is kept with the markdown it came from, so the excerpt
  // shown is empty while a new `markdown` is still parsing (never the text of
  // the previous one).
  const [parsed, setParsed] = useState<{ source: string; html: string } | null>(
    null,
  )
  useEffect(() => {
    // Ignore a parse that finishes after `markdown` changed or the component
    // unmounted, so a slow older parse cannot overwrite the current content.
    let active = true
    parseMarkdownToText(markdown)
      .then((text) => {
        if (active) setParsed({ source: markdown, html: text })
      })
      .catch(() => {
        if (active) setParsed({ source: markdown, html: '' })
      })
    return () => {
      active = false
    }
  }, [markdown])
  const contentHtml = parsed?.source === markdown ? parsed.html : ''
  return render ? render(contentHtml) : contentHtml
}
