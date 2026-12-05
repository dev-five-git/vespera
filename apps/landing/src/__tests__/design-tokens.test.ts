import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, it } from 'bun:test'

const APP_DIR = join(import.meta.dir, '..', '..')
const SRC_DIR = join(APP_DIR, 'src')

// Every `$token` used in a devup-ui prop must be defined in devup.json. An
// undefined token resolves to an undefined CSS variable, so the style silently
// does nothing (the mdx table header once used `$cardBg` / `$captionBold`).
const theme = JSON.parse(readFileSync(join(APP_DIR, 'devup.json'), 'utf-8'))
  .theme as {
  colors: Record<string, Record<string, string>>
  length: Record<string, Record<string, string>>
}

const defined = new Set<string>()
for (const group of [theme.colors, theme.length]) {
  for (const mode of Object.values(group)) {
    for (const name of Object.keys(mode)) defined.add(name)
  }
}

// `$name` as a standalone token: not preceded by an identifier character or
// another `$`, so `${...}` template interpolation and `a$b` never match.
const TOKEN = /(?<![\w$])\$([A-Za-z][A-Za-z0-9]*)/g

// Tokens referenced by a .ts/.tsx source. Every `$name` counts, including one
// inside a composite value such as `"solid 1px $border"`.
function codeTokens(source: string): string[] {
  return [...source.matchAll(TOKEN)].map((match) => match[1])
}

// Tokens referenced by an .mdx source. Prose (`$ref` in backticks) is not a
// token, so only JSX tags are scanned: fenced code blocks are removed first and
// each `<Tag ...>` span is checked for `$name`.
function mdxTokens(source: string): string[] {
  const withoutFences = source.replace(/^```[\s\S]*?^```/gm, '')
  return [...withoutFences.matchAll(/<[A-Za-z][^<>]*>/g)].flatMap((tag) =>
    [...tag[0].matchAll(TOKEN)].map((match) => match[1]),
  )
}

function tokensIn(file: string, source: string): string[] {
  return file.endsWith('.mdx') ? mdxTokens(source) : codeTokens(source)
}

function undefinedTokens(file: string, source: string): string[] {
  return tokensIn(file, source).filter((name) => !defined.has(name))
}

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((entry) => {
    const path = join(dir, entry)
    if (statSync(path).isDirectory()) return sourceFiles(path)
    return /\.(ts|tsx|mdx)$/.test(entry) ? [path] : []
  })
}

describe('design tokens', () => {
  it('only uses $tokens that devup.json defines', () => {
    const missing: string[] = []
    for (const file of sourceFiles(SRC_DIR)) {
      if (file.includes('__tests__')) continue
      const source = readFileSync(file, 'utf-8')
      for (const name of undefinedTokens(file, source)) {
        missing.push(`${file.slice(APP_DIR.length + 1)}: $${name}`)
      }
    }
    expect(missing).toEqual([])
  })

  it('catches an undefined $token inside a composite value', () => {
    expect(
      undefinedTokens('x.tsx', '<VStack borderRight="solid 1px $boder" />'),
    ).toEqual(['boder'])
    expect(undefinedTokens('x.ts', 'const v = `1px solid $boder`')).toEqual([
      'boder',
    ])
  })

  it('checks .mdx JSX tags but not prose or fenced code', () => {
    const mdx = [
      'Use `$ref` in prose and `$CATALINA` in backticks.',
      '',
      '```jsx',
      '<Text color="$notADefinedToken" />',
      '```',
      '',
      '<TableCell bg="solid 1px $boder">a</TableCell>',
    ].join('\n')
    expect(undefinedTokens('page.mdx', mdx)).toEqual(['boder'])
    expect(undefinedTokens('page.mdx', '<Text color="$text">x</Text>')).toEqual(
      [],
    )
  })
})
