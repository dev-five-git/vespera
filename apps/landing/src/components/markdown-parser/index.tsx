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
  const [contentHtml, setContentHtml] = useState('')
  useEffect(() => {
    // Ignore a parse that finishes after `markdown` changed or the component
    // unmounted, so a slow older parse cannot overwrite the current content.
    let active = true
    parseMarkdownToText(markdown).then((text) => {
      if (active) setContentHtml(text)
    })
    return () => {
      active = false
    }
  }, [markdown])
  return render ? render(contentHtml) : contentHtml
}
