import type { Metadata } from 'next'
import { notFound } from 'next/navigation'

import { SIDE_MENU_ITEMS, SideMenuItem } from '@/constants'
import {
  documentationModuleName,
  getDocumentationPagePaths,
  isDocumentationPage,
} from '@/lib/documentation-pages'

function findLabelFromSegments(
  items: SideMenuItem[],
  segments: string[],
): string | undefined {
  const [head, ...rest] = segments
  const match = items.find((item) => item.value === head)
  if (!match) return undefined
  if (rest.length === 0) return match.label
  return findLabelFromSegments(match.children ?? [], rest)
}

export const dynamicParams = false

export function generateStaticParams() {
  return getDocumentationPagePaths(SIDE_MENU_ITEMS.documentation).map(
    (name) => ({
      name,
    }),
  )
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ name: string[] }>
}): Promise<Metadata> {
  const { name } = await params
  const label =
    findLabelFromSegments(SIDE_MENU_ITEMS.documentation, name) ?? name.join(' ')
  const title = `Vespera - ${label}`
  const description = `${label} · Vespera documentation`
  const url = `/documentation/${name.join('/')}`
  return {
    title,
    description,
    alternates: {
      canonical: url,
    },
    openGraph: {
      title,
      description,
      url,
      siteName: 'Vespera',
    },
  }
}

export default async function Page({
  params,
}: {
  params: Promise<{ name: string[] }>
}) {
  const { name } = await params
  if (!isDocumentationPage(SIDE_MENU_ITEMS.documentation, name)) notFound()
  const { default: Documentation } = await import(
    `./${documentationModuleName(name)}.mdx`
  )
  return <Documentation />
}
