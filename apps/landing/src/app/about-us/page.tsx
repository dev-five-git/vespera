import { Grid, Text, VStack } from '@devup-ui/react'
import type { Metadata } from 'next'

import { AboutUs } from '@/components/about-us'

export const metadata: Metadata = {
  title: 'Vespera - About us',
  description: 'About the team behind Vespera',
  alternates: {
    canonical: '/about-us',
  },
  openGraph: {
    title: 'Vespera - About us',
    description: 'About the team behind Vespera',
    url: '/about-us',
    siteName: 'Vespera',
  },
}

export default function Page() {
  return (
    <VStack
      as="main"
      flex="1"
      gap="16px"
      maxW="1000px"
      minH="calc(100vh - 212px)"
      mx="auto"
      overflow="hidden"
      px="20px"
      py="100px"
      w="100%"
    >
      <Text color="$caption" typography="captionB">
        About us
      </Text>
      <VStack gap="$spacingSpacing40">
        <VStack gap="8px">
          <Text as="h1" color="$title" m="0" typography="h2">
            The team behind Vespera
          </Text>
          <Text color="$text" typography="body">
            Vespera is made by DEVFIVE and open source under the Apache License
            2.0. Its code, issues and changelog are on GitHub. Questions and
            ideas are welcome on Discord, or by mail to contact@devfive.kr.
          </Text>
        </VStack>
        <Grid
          gap="$spacingSpacing16"
          gridTemplateColumns={['repeat(1,1fr)', null, null, 'repeat(3, 1fr)']}
          gridTemplateRows="repeat(2, 1fr)"
        >
          <AboutUs href="https://devfive.kr" title="DEVFIVE" />
          <AboutUs
            href="https://github.com/dev-five-git/vespera"
            title="GitHub"
          />
          <AboutUs
            href="https://discord.com/invite/8zjcGc7cWh"
            title="Discord"
          />
        </Grid>
      </VStack>
    </VStack>
  )
}
