import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, it } from 'bun:test'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'
// @ts-expect-error the types of react-dom are a package nothing else here needs
import { renderToStaticMarkup } from 'react-dom/server'

import RootLayout from '@/app/layout'
import { PRETENDARD_FILES, PRETENDARD_WEIGHTS } from '@/lib/fonts'

const APP_DIR = join(import.meta.dir, '..', '..')
const SRC_DIR = join(APP_DIR, 'src')

const ranges = PRETENDARD_FILES.flatMap(({ unicodeRange }) =>
  unicodeRange.split(',').map((range) => {
    const [first, last = first] = range.slice('U+'.length).split('-')
    return [Number.parseInt(first, 16), Number.parseInt(last, 16)]
  }),
)

function isCovered(char: string) {
  const code = char.codePointAt(0)!
  return ranges.some(([first, last]) => first <= code && code <= last)
}

// What a source can put on the page in Pretendard: `code` has a font of its
// own, and comments are not shown.
function visibleText(file: string) {
  const source = readFileSync(join(SRC_DIR, file), 'utf-8')
  return file.endsWith('.mdx')
    ? source
        .replace(/^[ \t]*```[\s\S]*?^[ \t]*```/gm, '')
        .replace(/`[^`\n]+`/g, '')
    : source.replace(/\/\*[\s\S]*?\*\/|(?<=^|\s)\/\/.*$/gm, '')
}

describe('web fonts', () => {
  it('preloads small parts of a font, never a whole one', () => {
    const html = renderToStaticMarkup(
      <PathnameContext.Provider value="/">
        <RootLayout>{null}</RootLayout>
      </PathnameContext.Provider>,
    )
    const preloads = [...html.matchAll(/<link[^>]*as="font"[^>]*>/g)].map(
      ([link]) => /href="([^"]+)"/.exec(link)![1],
    )
    // Letters, digits and punctuation: 20 KB for each weight. The seven whole
    // files and the code font that used to be here were 7.5 MB.
    expect(preloads.length).toBeLessThanOrEqual(4)
    for (const url of preloads) expect(url).toEndWith('.subset.91.woff2')
  })

  it('cover every character of the site', () => {
    const ascii = Array.from({ length: 0x7f - 0x20 }, (_, i) =>
      String.fromCharCode(0x20 + i),
    )
    expect(ascii.filter((char) => !isCovered(char))).toEqual([])

    const missing = readdirSync(SRC_DIR, { recursive: true, encoding: 'utf-8' })
      .filter((file) => /\.(tsx?|mdx)$/.test(file) && !/__tests__/.test(file))
      .flatMap((file) =>
        [...new Set(visibleText(file))]
          .filter((char) => char > '~' && !isCovered(char))
          .map((char) => `${file}: ${char}`),
      )
    expect(missing).toEqual([])
  })

  it('come in exactly the weights the typography tokens use', () => {
    const { typography } = JSON.parse(
      readFileSync(join(APP_DIR, 'devup.json'), 'utf-8'),
    ).theme as { typography: Record<string, unknown> }
    const used = Object.values(typography)
      .flat()
      .flatMap((token) => (token as { fontWeight?: number })?.fontWeight ?? [])
    expect(PRETENDARD_WEIGHTS.map(({ fontWeight }) => fontWeight)).toEqual(
      [...new Set(used)].sort(),
    )
  })
})
