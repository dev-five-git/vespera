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

function tokensInText(text: string): string[] {
  return [...text.matchAll(TOKEN)].map((match) => match[1])
}

// The text of every string literal ('...', "...", `...`) in a .ts/.tsx source.
// Comments are skipped, and a template's `${...}` interpolation is code, so it
// is blanked out. A `$name` identifier (`const $el`) or one in a comment is
// therefore not a token, while one inside a string is.
function stringLiterals(source: string): string[] {
  const literals: string[] = []
  let i = 0
  while (i < source.length) {
    const c = source[i]
    const next = source[i + 1]
    if (c === '/' && next === '/') {
      const end = source.indexOf('\n', i)
      i = end === -1 ? source.length : end
    } else if (c === '/' && next === '*') {
      const end = source.indexOf('*/', i + 2)
      i = end === -1 ? source.length : end + 2
    } else if (c === '"' || c === "'") {
      // A quoted string cannot span lines, so an unmatched quote ends there.
      let j = i + 1
      while (j < source.length && source[j] !== c && source[j] !== '\n') {
        j += source[j] === '\\' ? 2 : 1
      }
      literals.push(source.slice(i + 1, j))
      i = j + 1
    } else if (c === '`') {
      let text = ''
      let j = i + 1
      while (j < source.length && source[j] !== '`') {
        if (source[j] === '\\') {
          text += source.slice(j, j + 2)
          j += 2
        } else if (source[j] === '$' && source[j + 1] === '{') {
          let depth = 1
          j += 2
          while (j < source.length && depth > 0) {
            if (source[j] === '{') depth++
            else if (source[j] === '}') depth--
            j++
          }
          text += ' '
        } else {
          text += source[j]
          j++
        }
      }
      literals.push(text)
      i = j + 1
    } else {
      i++
    }
  }
  return literals
}

// Tokens referenced by a .ts/.tsx source: every `$name` inside a string or
// template literal, including one inside a composite value such as
// `"solid 1px $border"`.
function codeTokens(source: string): string[] {
  return stringLiterals(source).flatMap(tokensInText)
}

// The text of each `<Tag ...>` in an .mdx source. A tag ends at the first `>`
// outside a quoted attribute value and outside a `{...}` expression, so the
// `>` of an arrow function (`onClick={() => go()}`) or of a quoted value does
// not end it. A `<` that starts no tag before the `>` ends nothing.
function jsxTags(source: string): string[] {
  const tags: string[] = []
  let i = 0
  while (i < source.length) {
    if (source[i] !== '<' || !/[A-Za-z]/.test(source[i + 1] ?? '')) {
      i++
      continue
    }
    let depth = 0
    let quote: string | null = null
    let end = -1
    for (let j = i + 1; j < source.length; j++) {
      const c = source[j]
      if (quote) {
        if (c === '\\') j++
        else if (c === quote) quote = null
      } else if (c === '"' || c === "'" || c === '`') {
        quote = c
      } else if (c === '{') {
        depth++
      } else if (c === '}') {
        depth--
      } else if (depth === 0 && c === '<') {
        break
      } else if (depth === 0 && c === '>') {
        end = j
        break
      }
    }
    if (end === -1) {
      i++
      continue
    }
    tags.push(source.slice(i, end + 1))
    i = end + 1
  }
  return tags
}

// Tokens referenced by an .mdx source. Prose (`$ref` in backticks) is not a
// token, so only JSX tags are scanned: fenced code blocks are removed first and
// each `<Tag ...>` span is checked for `$name`.
function mdxTokens(source: string): string[] {
  const withoutFences = source.replace(/^```[\s\S]*?^```/gm, '')
  return jsxTags(withoutFences).flatMap(tokensInText)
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

  it('catches an undefined $token in a template string after an interpolation', () => {
    expect(undefinedTokens('x.ts', 'const v = `${x} $boder`')).toEqual([
      'boder',
    ])
  })

  it('ignores a $name identifier and a $name in a comment', () => {
    const source = [
      'const $el = document.body',
      '// see $scope',
      '/* and $scope again */',
      'use($el)',
    ].join('\n')
    expect(undefinedTokens('x.ts', source)).toEqual([])
  })

  it('ends a JSX tag at its own > only, not at the > of an arrow or a quoted value', () => {
    expect(
      undefinedTokens(
        'page.mdx',
        '<Button onClick={() => go()} bg="$boder">x</Button>',
      ),
    ).toEqual(['boder'])
    expect(
      undefinedTokens(
        'page.mdx',
        '<Text title="a > b" color="$boder">x</Text>',
      ),
    ).toEqual(['boder'])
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
