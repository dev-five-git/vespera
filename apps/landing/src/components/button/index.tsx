import { Center, Flex, Text } from '@devup-ui/react'
import { ComponentProps } from 'react'

export function Button({
  children,
  ...props
}: Omit<ComponentProps<typeof Center<'button'>>, 'as'>) {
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
      <Flex alignItems="center">
        <Text typography="bodyLgEb">{children}</Text>
      </Flex>
    </Center>
  )
}
