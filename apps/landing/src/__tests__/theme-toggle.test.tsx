import { afterEach, describe, expect, it } from 'bun:test'
import { act, fireEvent, render, waitFor } from 'bun-test-env-dom'
import { useEffect } from 'react'

import { SearchProvider, useSearchContext } from '@/components/search/provider'
import { ContainerAnimator } from '@/components/sheet/container-animator'
import { LightThemeBoundary } from '@/components/theme/light-theme-boundary'
import { ThemeToggle } from '@/components/theme/theme-toggle'

const realCheckVisibility = Element.prototype.checkVisibility

afterEach(() => {
  Element.prototype.checkVisibility = realCheckVisibility
  document.body.style.removeProperty('overflow')
})

function DimmedProbe() {
  const { dimmed, setDimmed } = useSearchContext()
  useEffect(() => {
    setDimmed(true)
  }, [setDimmed])
  return <p>{dimmed ? 'dimmed' : 'idle'}</p>
}

describe('ThemeToggle', () => {
  it('applies the theme after the click has finished propagating', async () => {
    // Observed through the attribute setTheme writes: the devup-ui bun plugin
    // rejects the `@devup-ui/react` namespace as a value, so it cannot be spied.
    const root = document.documentElement
    root.removeAttribute('data-theme')
    try {
      const { getByLabelText } = render(<ThemeToggle>toggle</ThemeToggle>)

      fireEvent.click(getByLabelText('Toggle color theme'))
      // The swap would detach the button mid-dispatch if it ran synchronously.
      expect(root.getAttribute('data-theme')).toBeNull()

      await waitFor(() => expect(root.getAttribute('data-theme')).toBe('light'))
    } finally {
      root.removeAttribute('data-theme')
      localStorage.removeItem('__DF_THEME_SELECTED__')
    }
  })

  it('keeps an open side sheet open when a toggle inside it is clicked', async () => {
    // happy-dom reports no visibility, which would leave the sheet untracked.
    Element.prototype.checkVisibility = () => true

    let closed = 0
    const { getByLabelText } = render(
      <ContainerAnimator
        isOpen
        setIsOpen={() => {
          closed++
        }}
      >
        <LightThemeBoundary>
          <ThemeToggle>light</ThemeToggle>
        </LightThemeBoundary>
        <LightThemeBoundary reverse>
          <ThemeToggle>dark</ThemeToggle>
        </LightThemeBoundary>
      </ContainerAnimator>,
    )

    // ContainerAnimator attaches its outside-click listener in a setTimeout(0),
    // so let that run before the click; otherwise nothing can be counted.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    await act(async () => {
      fireEvent.click(getByLabelText('Toggle color theme'))
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(closed).toBe(0)

    // Positive control: the listener is live, so a click outside closes it.
    fireEvent.click(document.body)
    await waitFor(() => expect(closed).toBe(1))
  })

  it('still dismisses the dimmed search when the header toggle is clicked', async () => {
    const { getByLabelText, getByText } = render(
      <SearchProvider>
        <DimmedProbe />
        <ThemeToggle>toggle</ThemeToggle>
      </SearchProvider>,
    )
    expect(getByText('dimmed')).toBeTruthy()

    fireEvent.click(getByLabelText('Toggle color theme'))

    await waitFor(() => expect(getByText('idle')).toBeTruthy())
  })
})
