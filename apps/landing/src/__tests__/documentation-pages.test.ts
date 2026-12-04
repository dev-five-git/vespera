import { describe, expect, it } from 'bun:test'

import { SIDE_MENU_ITEMS } from '@/constants'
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

describe('documentationModuleName', () => {
  it('joins a page path into its MDX module name', () => {
    expect(documentationModuleName(['theme', 'theme-2'])).toBe('theme.theme-2')
  })
})
