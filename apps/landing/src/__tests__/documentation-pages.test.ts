import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, it } from 'bun:test'

import { SIDE_MENU_ITEMS, SideMenuItem } from '@/constants'
import {
  documentationModuleName,
  getDocumentationPagePaths,
  isDocumentationPage,
} from '@/lib/documentation-pages'

const DOCUMENTATION = SIDE_MENU_ITEMS.documentation

describe('getDocumentationPagePaths', () => {
  it('lists nested pages as separate segment paths', () => {
    const paths = getDocumentationPagePaths(DOCUMENTATION)

    expect(paths).toContainEqual(['api'])
    expect(paths).toContainEqual(['api', 'api-3'])
    expect(paths).toContainEqual(['theme', 'theme-2'])
  })
})

// The side menu only opens and closes a group: the page of the group itself has
// to be linked from somewhere else.
describe('the page of a group', () => {
  const docs = join(import.meta.dir, '../app/documentation/[...name]')
  const links = readdirSync(docs)
    .filter((file) => file.endsWith('.mdx'))
    .flatMap((file) => [
      ...readFileSync(join(docs, file), 'utf8').matchAll(/\]\(([^)#]+)/g),
    ])
    .map(([, link]) => link)

  it.each(
    DOCUMENTATION.filter(({ children }) => children).map(({ value }) => value),
  )('is linked: %s', (value) => {
    expect(links).toContain(`/documentation/${value}`)
  })
})

describe('isDocumentationPage', () => {
  it('accepts the nested page path', () => {
    expect(isDocumentationPage(DOCUMENTATION, ['api', 'api-3'])).toBe(true)
  })

  it('rejects a single dotted segment that would alias a nested page', () => {
    expect(isDocumentationPage(DOCUMENTATION, ['api.api-3'])).toBe(false)
    expect(isDocumentationPage(DOCUMENTATION, ['theme.theme-2'])).toBe(false)
  })

  it('rejects unknown and partial paths', () => {
    expect(isDocumentationPage(DOCUMENTATION, ['api', 'api-9'])).toBe(false)
    expect(isDocumentationPage(DOCUMENTATION, ['api-3'])).toBe(false)
    expect(isDocumentationPage(DOCUMENTATION, [])).toBe(false)
  })
})

describe('dotted segments', () => {
  // `a.b` as one value and the nested page `a` > `b` would both map to
  // `a.b.mdx`, so only the nested page may be served.
  const DOTTED: SideMenuItem[] = [
    { label: 'Dotted', value: 'a.b' },
    { label: 'A', value: 'a', children: [{ label: 'B', value: 'b' }] },
  ]

  it('accepts only the nested page, never the dotted single segment', () => {
    expect(isDocumentationPage(DOTTED, ['a', 'b'])).toBe(true)
    expect(isDocumentationPage(DOTTED, ['a.b'])).toBe(false)
    expect(getDocumentationPagePaths(DOTTED)).toEqual([['a'], ['a', 'b']])
  })

  it('refuses to name a module for a dotted segment', () => {
    expect(() => documentationModuleName(['a.b'])).toThrow()
  })
})

describe('documentationModuleName', () => {
  it('joins a page path into its MDX module name', () => {
    expect(documentationModuleName(['theme', 'theme-2'])).toBe('theme.theme-2')
  })
})
