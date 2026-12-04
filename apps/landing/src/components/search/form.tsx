'use client'
import { Box } from '@devup-ui/react'
import { useRouter } from 'next/navigation'
import { ComponentProps } from 'react'

// Encodes the query so `&`, `#`, `+` and `%` in it survive the round trip.
export function buildSearchHref(search: string) {
  return `?${new URLSearchParams({ search })}`
}

export function Form(props: Omit<ComponentProps<typeof Box<'form'>>, 'as'>) {
  const router = useRouter()
  return (
    <Box
      as="form"
      display="contents"
      onSubmit={(e) => {
        e.preventDefault()
        const formData = new FormData(e.target as HTMLFormElement)
        const search = formData.get('search')
        if (search) router.push(buildSearchHref(search.toString()))
      }}
      {...props}
    />
  )
}

export { Form as SearchForm }
