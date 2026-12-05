import { describe, expect, it } from 'bun:test'
import { render } from 'bun-test-env-dom'

import { Footer } from '@/components/footer'

// The root <html> is lang="en", but the footer contact heading is Korean. The
// Korean text must carry its own lang so screen readers pronounce it as Korean.
describe('Footer language', () => {
  it('marks the Korean contact heading with lang="ko"', () => {
    const { container } = render(<Footer />)
    const korean = container.querySelector('[lang="ko"]')

    expect(korean?.textContent).toBe('문의 및 의견 제출')
  })

  it('keeps the English copyright line outside any Korean lang', () => {
    const { container } = render(<Footer />)
    const copyright = Array.from(container.querySelectorAll('*')).find((el) =>
      el.textContent?.startsWith('Copyright'),
    )

    expect(copyright).toBeDefined()
    expect(copyright?.closest('[lang="ko"]')).toBeNull()
  })
})
