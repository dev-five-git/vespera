import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { afterAll, describe, expect, it } from 'bun:test'

import { SIDE_MENU_ITEMS } from '@/constants'
import {
  documentationModuleName,
  getDocumentationPagePaths,
} from '@/lib/documentation-pages'

const LANDING = join(import.meta.dir, '..', '..')
const DOCS = join('src', 'app', 'documentation', '[...name]')

const sandbox = mkdtempSync(join(tmpdir(), 'landing-search-index-'))
afterAll(() => rmSync(sandbox, { recursive: true, force: true }))

// `script.js` reads `src/**/*.mdx` and writes `public/search.json` relative to
// the current directory, so each run gets a directory of its own.
function generate(name: string, fill: (docs: string) => void) {
  const cwd = join(sandbox, name)
  mkdirSync(join(cwd, 'public'), { recursive: true })
  mkdirSync(join(cwd, DOCS), { recursive: true })
  fill(join(cwd, DOCS))
  const run = Bun.spawnSync(['node', join(LANDING, 'script.js')], { cwd })
  return {
    exitCode: run.exitCode,
    stderr: run.stderr.toString(),
    index: () =>
      JSON.parse(readFileSync(join(cwd, 'public', 'search.json'), 'utf-8')) as {
        text: string
        title: string
        url: string
      }[],
  }
}

describe('search index', () => {
  // `dev` and `build` generate the index from the MDX pages before Next runs,
  // so a tracked copy is never served and only goes stale. `check-ignore`
  // answers 0 for a path that is ignored AND not tracked (128: no repository).
  const ignored = Bun.spawnSync(
    ['git', 'check-ignore', '-q', 'public/search.json'],
    { cwd: LANDING },
  ).exitCode

  it.skipIf(ignored === 128)('is generated, not tracked', () => {
    expect(ignored).toBe(0)
  })

  it('holds exactly the documentation pages, with their current text', () => {
    const { exitCode, index } = generate('pages', (docs) =>
      cpSync(join(LANDING, DOCS), docs, { recursive: true }),
    )
    expect(exitCode).toBe(0)

    const pages = getDocumentationPagePaths(SIDE_MENU_ITEMS.documentation)
    const entries = index()
    expect(entries.map(({ url }) => url).sort()).toEqual(
      pages.map((path) => `/documentation/${path.join('/')}`).sort(),
    )
    for (const path of pages) {
      const source = readFileSync(
        join(LANDING, DOCS, `${documentationModuleName(path)}.mdx`),
        'utf-8',
      )
      const entry = entries.find(
        ({ url }) => url === `/documentation/${path.join('/')}`,
      )
      expect(source).toEndWith(entry!.text)
      expect(entry!.text).toStartWith(`# ${entry!.title}`)
    }
  })

  it('fails when no page is found, instead of shipping an empty index', () => {
    const { exitCode, stderr } = generate('empty', () => {})
    expect(exitCode).not.toBe(0)
    expect(stderr).toContain('no documentation page')
  })

  it('fails for a page without a heading, which could not be listed', () => {
    const { exitCode, stderr } = generate('untitled', (docs) => {
      writeFileSync(join(docs, 'titled.mdx'), '# Titled\n')
      writeFileSync(join(docs, 'untitled.mdx'), 'text only\n')
    })
    expect(exitCode).not.toBe(0)
    expect(stderr).toContain('untitled.mdx')
  })
})
