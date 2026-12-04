import { Center, css, Flex, Text } from '@devup-ui/react'
import Link from 'next/link'
import { ComponentProps } from 'react'

type ButtonProps = Omit<ComponentProps<typeof Center<'button'>>, 'as'> & {
  /**
   * When set, the button renders as a Next.js `Link` to this path. The `<a>`
   * itself carries the button styles, so there is one focusable element and no
   * `<button>` nested inside an `<a>`. Element props (`onClick`, ...) apply to
   * the `<button>` form only.
   */
  href?: string
}

// Mirrors the `<button>` branch below for the `href` branch, which must be a
// Link (so it cannot be a Center `as="button"`).
const linkButtonClassName = css({
  _active: {
    bg: '$title',
    color: '$vesperaPrimary',
  },
  _hover: {
    bg: '$text',
  },
  alignItems: 'center',
  bg: '$title',
  border: 'none',
  borderRadius: '100px',
  color: '$vesperaBg',
  cursor: 'pointer',
  display: 'flex',
  justifyContent: 'center',
  px: ['28px', null, null, null, '$spacingSpacing32'],
  py: ['10px', null, null, null, '$spacingSpacing12'],
  styleOrder: 1,
  textDecoration: 'none',
  transition: 'all .1s',
})

export function Button({ children, href, ...props }: ButtonProps) {
  const label = (
    <Flex alignItems="center">
      <Text typography="bodyLgEb">{children}</Text>
    </Flex>
  )

  if (href !== undefined) {
    return (
      <Link className={linkButtonClassName} href={href}>
        {label}
      </Link>
    )
  }

  return (
    <Center
      _active={{
        bg: '$title',
        color: '$vesperaPrimary',
      }}
      _hover={{
        bg: '$text',
      }}
      as="button"
      bg="$title"
      border="none"
      borderRadius="100px"
      color="$vesperaBg"
      cursor="pointer"
      px={['28px', null, null, null, '$spacingSpacing32']}
      py={['10px', null, null, null, '$spacingSpacing12']}
      styleOrder={1}
      transition="all .1s"
      {...props}
    >
      {label}
    </Center>
  )
}
