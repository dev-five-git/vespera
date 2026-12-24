import { Flex, Text, VStack } from '@devup-ui/react'

export function AboutUs({ href, title }: { href: string; title: string }) {
  return (
    <Flex
      _hover={{
        bg: '$cardBase',
        border: 'solid 1px $caption',
      }}
      alignItems="flex-end"
      as="a"
      bg="$containerBackground"
      border="solid 1px $border"
      borderRadius="$spacingSpacing08"
      cursor="pointer"
      href={href}
      justifyContent="space-between"
      overflow="hidden"
      px="24px"
      py="$spacingSpacing24"
      rel="noopener noreferrer"
      target="_blank"
      transition="all .1s"
    >
      <Flex flex="1">
        <VStack flex="1" gap="4px">
          <Text color="$title" typography="bodyLg">
            {title}
          </Text>
          <Text color="$caption" typography="buttonSm">
            {href.replace('https://', '')}
          </Text>
        </VStack>
      </Flex>
    </Flex>
  )
}
