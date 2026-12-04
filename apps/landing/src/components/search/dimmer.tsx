'use client'
import { ComponentProps } from 'react'

import { Dimmer as BaseDimmer } from '../dimmer'
import { useSheetRouter } from '../sheet/router'
import { useSearchContext } from './provider'

export function Dimmer(props: ComponentProps<typeof BaseDimmer>) {
  const { dimmed } = useSearchContext()
  const { route } = useSheetRouter()
  // `dimmed` comes last so a caller cannot override the search state.
  return <BaseDimmer {...props} dimmed={dimmed || route === 'search'} />
}

export { Dimmer as SearchDimmer }
