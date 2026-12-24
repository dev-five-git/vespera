'use client'
import { Box, Flex, Grid, Text, VStack } from '@devup-ui/react'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { useId, useState } from 'react'

import { SideMenuItem } from '@/constants'

export function SideMenuIcon({ expanded = false }: { expanded?: boolean }) {
  return (
    <Box
      bg="$title"
      boxSize="16px"
      maskImage="url('/icons/chevron.svg')"
      maskPos="center"
      maskRepeat="no-repeat"
      maskSize="contain"
      transform={expanded ? 'rotate(90deg)' : 'rotate(0deg)'}
      transition="transform 0.2s ease-in-out"
    />
  )
}

// A parent item only toggles its children, so it is a button (a disclosure
// control: no history entry, no `#` in the URL). Only leaf items are links.
export function SideMenu({
  hrefPrefix = '/documentation',
  value,
  childMenus,
  children,
}: {
  hrefPrefix?: string
  value?: string
  childMenus?: SideMenuItem[]
  children?: React.ReactNode
}) {
  const childRegionId = useId()
  const pathname = usePathname()
  const href = [hrefPrefix, value].join('/')
  const isCurrent = pathname === href
  // The page being shown is this item's own or that of an item below it.
  const holdsCurrent = `${pathname}/`.startsWith(`${href}/`)
  // A group opens when the reader arrives at a page in it, from wherever they
  // come, and otherwise stays the way they left it.
  const [expanded, setExpanded] = useState(holdsCurrent)
  const [heldCurrent, setHeldCurrent] = useState(holdsCurrent)
  if (holdsCurrent !== heldCurrent) {
    setHeldCurrent(holdsCurrent)
    if (holdsCurrent) setExpanded(true)
  }
  const isSelected = isCurrent || (holdsCurrent && !expanded)
  const label = (
    <Text
      _groupActive={{
        color: '$title',
      }}
      _groupHover={{
        color: '$title',
      }}
      color={isSelected ? '$title' : '$textSub'}
      flex="1"
      typography="buttonSm"
    >
      {children}
    </Text>
  )
  return (
    <>
      {childMenus ? (
        <Flex
          _active={{
            bg: '$vesperaActive',
          }}
          _hover={{
            bg: '$vesperaHover',
          }}
          alignItems="center"
          aria-controls={childRegionId}
          aria-expanded={expanded}
          as="button"
          bg={isSelected ? '$vesperaSelected' : 'transparent'}
          border="none"
          borderRadius="$spacingSpacing08"
          cursor="pointer"
          data-group
          gap="$spacingSpacing08"
          onClick={() => setExpanded((prev) => !prev)}
          pl="$spacingSpacing16"
          pr="$spacingSpacing12"
          py={['$spacingSpacing12', null, null, null, '$spacingSpacing08']}
          textAlign="left"
          type="button"
          w="100%"
        >
          {label}
          <SideMenuIcon expanded={expanded} />
        </Flex>
      ) : (
        <Link aria-current={isCurrent ? 'page' : undefined} href={href}>
          <Flex
            _active={{
              bg: '$vesperaActive',
            }}
            _hover={{
              bg: '$vesperaHover',
            }}
            alignItems="center"
            bg={isSelected ? '$vesperaSelected' : 'transparent'}
            borderRadius="$spacingSpacing08"
            data-group
            gap="$spacingSpacing08"
            pl="$spacingSpacing16"
            pr="$spacingSpacing12"
            py={['$spacingSpacing12', null, null, null, '$spacingSpacing08']}
          >
            {label}
          </Flex>
        </Link>
      )}

      {childMenus && (
        <Grid
          gridTemplateRows={expanded ? '1fr' : '0fr'}
          transition="grid-template-rows 0.2s ease-in-out"
        >
          {/* A collapsed region is clipped by its 0fr grid row, so it must also
              leave the tab order and the accessibility tree. */}
          <Box id={childRegionId} inert={!expanded} overflow="hidden">
            <Flex gap="2px">
              <Box borderRight="solid 1px $border" w="16px" />
              <VStack flexGrow="1">
                {childMenus.map(({ value, label, children: childMenus }) => (
                  <SideMenu
                    key={value}
                    childMenus={childMenus}
                    hrefPrefix={href}
                    value={value}
                  >
                    {label}
                  </SideMenu>
                ))}
              </VStack>
            </Flex>
          </Box>
        </Grid>
      )}
    </>
  )
}
