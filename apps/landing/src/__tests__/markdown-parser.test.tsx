import { describe, expect, it } from 'bun:test'
import { render, waitFor } from 'bun-test-env-dom'

import { MarkdownParser } from '@/components/markdown-parser'

function view(content: string) {
  return <output>{content}</output>
}

describe('MarkdownParser', () => {
  it('does not keep the previous excerpt while the new markdown parses', async () => {
    const { container, rerender } = render(
      <MarkdownParser markdown="# First" render={view} />,
    )
    await waitFor(() => expect(container.textContent).toContain('First'))

    rerender(<MarkdownParser markdown="# Second" render={view} />)

    // The parse of "# Second" has not resolved yet, so no stale text remains.
    expect(container.textContent).toBe('')
    await waitFor(() => expect(container.textContent).toContain('Second'))
  })

  it('clears the excerpt when the parse rejects instead of leaving it stale', async () => {
    const { container, rerender } = render(
      <MarkdownParser markdown="# Good" render={view} />,
    )
    await waitFor(() => expect(container.textContent).toContain('Good'))

    // A non-string input makes the parser reject (TypeError inside unified).
    rerender(
      <MarkdownParser markdown={123 as unknown as string} render={view} />,
    )

    await waitFor(() => expect(container.textContent).toBe(''))
  })
})
