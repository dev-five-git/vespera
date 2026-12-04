import { Box } from '@devup-ui/react'
import { describe, expect, it } from 'bun:test'
import { render } from 'bun-test-env-dom'

import { _components } from '@/mdx-components'

const MdxTable = _components.table

// Pipe tables in MDX use the `table` override, not the `Table` component. A
// wide table must scroll inside the same overflow container that `Table` uses,
// otherwise a long unbreakable cell widens the whole page on a phone.
describe('MDX table override', () => {
  it('wraps the table in the overflow:auto container used by Table', () => {
    // devup-ui class names are derived from the style values, so the same
    // props rendered here produce the class the wrapper must carry.
    const { container: reference } = render(
      <Box maxW="100%" overflow="auto" w="100%" />,
    )
    const scrollClass = (reference.firstElementChild as HTMLElement).className

    const { container } = render(
      <MdxTable>
        <tbody>
          <tr>
            <td>cell</td>
          </tr>
        </tbody>
      </MdxTable>,
    )
    const table = container.querySelector('table')
    const wrapper = table?.parentElement
    expect(wrapper).toBeTruthy()
    expect(wrapper?.className).toBe(scrollClass)
    expect(container.firstElementChild).toBe(wrapper ?? null)
  })
})
