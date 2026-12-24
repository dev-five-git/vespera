import { describe, expect, it } from 'bun:test'
import { render } from 'bun-test-env-dom'

import AboutUsPage from '@/app/about-us/page'

describe('About us', () => {
  it('has cards that lead somewhere, each to its own place', () => {
    const { container, getAllByRole } = render(<AboutUsPage />)

    expect(container.textContent).not.toMatch(/lorem ipsum/i)
    const links = getAllByRole('link').map((link) => link.getAttribute('href'))
    expect(links).toHaveLength(3)
    expect(new Set(links).size).toBe(3)
    for (const link of links) expect(link).toStartWith('https://')
  })
})
