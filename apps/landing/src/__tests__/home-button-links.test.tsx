import { describe, expect, it } from 'bun:test'
import { render } from 'bun-test-env-dom'

import HomePage from '@/app/page'
import { HeaderProvider } from '@/components/header/header-provider'
import { SheetRouter } from '@/components/sheet/router'

function renderHomePage() {
  return render(
    <SheetRouter>
      <HeaderProvider>
        <HomePage />
      </HeaderProvider>
    </SheetRouter>,
  )
}

describe('HomePage call-to-action buttons', () => {
  it('renders each CTA as a single link with no button inside an anchor', () => {
    const { container } = renderHomePage()

    expect(container.querySelectorAll('a button').length).toBe(0)
    expect(container.querySelectorAll('button a').length).toBe(0)
  })

  it('makes the styled CTA itself the focusable anchor', () => {
    const { getByText } = renderHomePage()

    const getStarted = getByText('Get started').closest('a')
    expect(getStarted?.getAttribute('href')).toBe('/documentation/installation')
    expect(getStarted?.querySelector('button')).toBeNull()

    const learnMore = getByText('Learn more').closest('a')
    // `/documentation` only redirects there: one more fetch after the click.
    expect(learnMore?.getAttribute('href')).toBe('/documentation/overview')
    expect(learnMore?.querySelector('button')).toBeNull()
  })
})
