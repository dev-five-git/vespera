import type { SideMenuItem } from '@/constants'

/**
 * Every documentation page as its path of side-menu values, e.g.
 * `['theme', 'theme-2']` for the nested `theme-2` item under `theme`.
 *
 * Paths stay arrays: joining them with a separator would let one dotted
 * route segment (`api.api-3`) alias a nested page (`api` > `api-3`).
 */
export function getDocumentationPagePaths(items: SideMenuItem[]): string[][] {
  function collect(item: SideMenuItem, parent: string[]): string[][] {
    const path = [...parent, item.value]
    return [
      path,
      ...(item.children?.flatMap((child) => collect(child, path)) ?? []),
    ]
  }

  return items.flatMap((item) => collect(item, []))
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
  return segments.join('.')
}
