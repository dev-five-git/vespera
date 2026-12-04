import { describe, expect, it } from 'bun:test'
import { fireEvent, render } from 'bun-test-env-dom'

import {
  ExampleContainer,
  ExampleImage,
  ExampleProvider,
} from '@/components/app/example'

const examples = [
  { id: 'one', title: 'One', description: 'first', imageUrl: '/one.png' },
  { id: 'two', title: 'Two', description: 'second', imageUrl: '/two.png' },
]

describe('ExampleContainer keyboard selection', () => {
  it('selects the example when Enter is pressed on the container itself', () => {
    const { getByTestId, getByAltText } = render(
      <ExampleProvider defaultSelected="one" examples={examples}>
        <ExampleContainer data-testid="two" value="two" />
        <ExampleImage />
      </ExampleProvider>,
    )
    expect(getByAltText('One')).toBeTruthy()

    fireEvent.keyDown(getByTestId('two'), { key: 'Enter' })

    expect(getByAltText('Two')).toBeTruthy()
  })

  it('selects the example when Space is pressed on the container itself', () => {
    const { getByTestId, getByAltText } = render(
      <ExampleProvider defaultSelected="one" examples={examples}>
        <ExampleContainer data-testid="two" value="two" />
        <ExampleImage />
      </ExampleProvider>,
    )

    fireEvent.keyDown(getByTestId('two'), { key: ' ' })

    expect(getByAltText('Two')).toBeTruthy()
  })

  it('leaves Enter on a nested button to the button', () => {
    const { getByTestId, getByAltText } = render(
      <ExampleProvider defaultSelected="two" examples={examples}>
        <ExampleContainer data-testid="one" value="one">
          <button data-testid="inner" type="button">
            inner action
          </button>
        </ExampleContainer>
        <ExampleImage />
      </ExampleProvider>,
    )

    // fireEvent returns false when the keydown was default-prevented. A nested
    // control keeps its native activation, so it must not be prevented and the
    // container must not select itself.
    const notPrevented = fireEvent.keyDown(getByTestId('inner'), {
      key: 'Enter',
    })

    expect(notPrevented).toBe(true)
    expect(getByAltText('Two')).toBeTruthy()
  })

  it('still calls the caller onKeyDown for a nested key press', () => {
    const seen: string[] = []
    const { getByTestId } = render(
      <ExampleProvider defaultSelected="two" examples={examples}>
        <ExampleContainer
          data-testid="one"
          onKeyDown={(event) => seen.push(event.key)}
          value="one"
        >
          <button data-testid="inner" type="button">
            inner action
          </button>
        </ExampleContainer>
      </ExampleProvider>,
    )

    fireEvent.keyDown(getByTestId('inner'), { key: 'Enter' })

    expect(seen).toEqual(['Enter'])
  })
})
