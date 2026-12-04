import type { SideMenuItem } from '@/constants'

/**
 * A segment is usable only when it holds no `.`: the MDX module name joins
 * segments with `.`, so `['a.b']` and the nested `['a', 'b']` would otherwise
 * resolve to the same `a.b.mdx`. Pages with a dotted segment are not served.
 */
function isModuleSegment(value: string): boolean {
  return !value.includes('.')
}

/**
 * Every documentation page as its path of side-menu values, e.g.
 * `['theme', 'theme-2']` for the nested `theme-2` item under `theme`.
 *
 * Paths stay arrays: joining them with a separator would let one dotted
 * route segment (`api.api-3`) alias a nested page (`api` > `api-3`). Paths
 * with a dotted segment are left out, so `generateStaticParams` and
 * `isDocumentationPage` agree on the served pages.
 */
export function getDocumentationPagePaths(items: SideMenuItem[]): string[][] {
  function collect(item: SideMenuItem, parent: string[]): string[][] {
    const path = [...parent, item.value]
    return [
      path,
      ...(item.children?.flatMap((child) => collect(child, path)) ?? []),
    ]
  }

  return items
    .flatMap((item) => collect(item, []))
    .filter((path) => path.every(isModuleSegment))
}

/** True only when `segments` is exactly the path of a known page. */
export function isDocumentationPage(
  items: SideMenuItem[],
  segments: string[],
): boolean {
  return getDocumentationPagePaths(items).some(
    (path) =>
      path.length === segments.length &&
      path.every((value, index) => value === segments[index]),
  )
}

/**
 * MDX module for a page path (`theme.theme-2.mdx`). Only call this after
 * `isDocumentationPage` accepted the path.
 */
export function documentationModuleName(segments: string[]): string {
  if (!segments.every(isModuleSegment)) {
    throw new Error(`Documentation path has a dotted segment: ${segments}`)
  }
  return segments.join('.')
}
