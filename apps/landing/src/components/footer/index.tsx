import { css } from '@devup-ui/react'
import { Box, Flex, Text, VStack } from '@devup-ui/react'
import Link from 'next/link'

export function Footer() {
  return (
    <Flex
      as="footer"
      bg="#2F313B"
      gap={['20px', null, null, 'initial']}
      justifyContent={[null, null, null, 'center']}
      px={['20px', null, null, 'initial']}
      py={['30px', null, null, '60px']}
    >
      <VStack
        flex="1"
        flexDir={['column-reverse', null, null, 'row']}
        gap="20px"
        maxW="1280px"
        px={[null, null, null, '30px']}
        w="100%"
      >
        <VStack gap="20px">
          <Text color="#FFF" typography="footerB" wordBreak="keep-all">
            <span lang="ko">문의 및 의견 제출</span>
            <br />
            contact@devfive.kr
          </Text>
          <Text color="#CACACA" typography="footerCopy">
            Copyright © DEVFIVE. All Rights Reserved.{' '}
          </Text>
        </VStack>
        <Link
          className={css({
            display: 'flex',
            flex: '1',
            gap: '4px',
            justifyContent: ['flex-start', null, null, 'flex-end'],
          })}
          href="https://devfive.kr"
        >
          <Text color="#FFF" typography="footerB">
            DEVFIVE{' '}
          </Text>
          <Box
            bg="#FFF"
            boxSize="24px"
            maskImage="url('/icons/external-link.svg')"
            maskPos="center"
            maskRepeat="no-repeat"
            maskSize="contain"
          />
        </Link>
      </VStack>
    </Flex>
  )
}
