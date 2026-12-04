'use client'
import { Box } from '@devup-ui/react'
import { useRouter } from 'next/navigation'
import { ComponentProps } from 'react'

// Encodes the query so `&`, `#`, `+` and `%` in it survive the round trip.
export function buildSearchHref(search: string) {
  return `?${new URLSearchParams({ search })}`
}

export function Form({
  onSubmit: propOnSubmit,
  ...props
}: Omit<ComponentProps<typeof Box<'form'>>, 'as'>) {
  const router = useRouter()
  return (
    <Box
      as="form"
      display="contents"
      {...props}
      onSubmit={(e) => {
        // A caller's onSubmit runs first; the search navigation always runs.
        propOnSubmit?.(e)
        e.preventDefault()
        const formData = new FormData(e.target as HTMLFormElement)
        const search = formData.get('search')
        if (search) router.push(buildSearchHref(search.toString()))
      }}
    />
  )
}

export { Form as SearchForm }
