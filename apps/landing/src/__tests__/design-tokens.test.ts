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

// A JSX frame stack for .tsx sources. `code` is JavaScript (its `depth` counts
// the braces opened inside it), `tag` is the inside of an opening tag, and
// `children` is JSX text between a tag and its closing tag, where quotes,
// `//` and `/*` are plain text rather than string or comment delimiters.
type Frame = { k: 'code'; depth: number } | { k: 'tag' } | { k: 'children' }

// `<` starts a JSX tag (or fragment) when a letter or `>` follows it and the
// character before it cannot end an identifier or call, so `useState<string>`
// (a generic) is not mistaken for a tag.
// A TSX generic arrow (`<T,>(x: T) => x`, `<T extends object>(x: T) => x`) is
// a type parameter list, not a tag: its `>` would otherwise open JSX children
// and hide the quoted strings after it. It needs a top-level comma or
// `extends` before its closing `>` (TSX requires one), and a `(` right after
// it. Bounds may nest generics (`<T extends Array<number>>`) and arrows
// (`=>`); a quote, brace or `=` default at the top level means a tag.
function isGenericArrowParams(source: string, i: number): boolean {
  if (!/[A-Za-z_$]/.test(source[i + 1] ?? '')) return false
  let depth = 0
  let typeParams = false
  for (let j = i; j < Math.min(source.length, i + 300); j++) {
    const c = source[j]
    if (c === '<') depth++
    else if (c === '>' && source[j - 1] !== '=') {
      depth--
      if (depth === 0) return typeParams && /^\s*\(/.test(source.slice(j + 1))
    } else if (depth === 1) {
      if (/["'`{}\n]/.test(c) || (c === '=' && source[j + 1] !== '>')) {
        return false
      }
      typeParams ||= c === ',' || /^\sextends\s/.test(source.slice(j - 1))
    }
  }
  return false
}

function startsJsxTag(source: string, i: number): boolean {
  const next = source[i + 1] ?? ''
  if (!/[A-Za-z>]/.test(next)) return false
  if (isGenericArrowParams(source, i)) return false
  return i === 0 || !/[\w$)\]]/.test(source[i - 1])
}

// The body of a quoted literal starting at `i`, and the index after its closing
// quote. A code string cannot span lines, so an unmatched quote ends there; a
// JSX attribute value may.
function quoted(
  source: string,
  i: number,
  multiline: boolean,
): { text: string; end: number } {
  const q = source[i]
  let j = i + 1
  while (
    j < source.length &&
    source[j] !== q &&
    (multiline || source[j] !== '\n')
  ) {
    j += source[j] === '\\' ? 2 : 1
  }
  return { text: source.slice(i + 1, j), end: j + 1 }
}

// The text of a template literal starting at `i`, with each `${...}` blanked
// out (it is code), and the index after its closing backtick.
function template(source: string, i: number): { text: string; end: number } {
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
  return { text, end: j + 1 }
}

// The text of every string literal ('...', "...", `...`) in a .ts/.tsx source.
// Comments are skipped, and a template's `${...}` interpolation is code, so it
// is blanked out. A `$name` identifier (`const $el`) or one in a comment is
// therefore not a token, while one inside a string is. In a .tsx source, JSX
// text is skipped (an apostrophe or `//` there is prose), while the quoted
// attribute values of a tag and the strings of a `{...}` expression are kept.
function stringLiterals(source: string, jsx: boolean): string[] {
  const literals: string[] = []
  const frames: Frame[] = [{ k: 'code', depth: 0 }]
  let i = 0
  while (i < source.length) {
    const top = frames[frames.length - 1]
    const c = source[i]
    const next = source[i + 1]
    if (top.k === 'tag') {
      if (c === '"' || c === "'") {
        const s = quoted(source, i, true)
        literals.push(s.text)
        i = s.end
      } else if (c === '{') {
        frames.push({ k: 'code', depth: 0 })
        i++
      } else if (c === '/' && next === '>') {
        frames.pop()
        i += 2
      } else if (c === '>') {
        frames.pop()
        frames.push({ k: 'children' })
        i++
      } else {
        i++
      }
    } else if (top.k === 'children') {
      if (c === '<' && next === '/') {
        const end = source.indexOf('>', i)
        i = end === -1 ? source.length : end + 1
        if (frames.length > 1) frames.pop()
      } else if (c === '<' && /[A-Za-z>]/.test(next ?? '')) {
        if (next === '>') {
          frames.push({ k: 'children' })
          i += 2
        } else {
          frames.push({ k: 'tag' })
          i++
        }
      } else if (c === '{') {
        frames.push({ k: 'code', depth: 0 })
        i++
      } else {
        i++
      }
    } else if (c === '/' && next === '/') {
      const end = source.indexOf('\n', i)
      i = end === -1 ? source.length : end
    } else if (c === '/' && next === '*') {
      const end = source.indexOf('*/', i + 2)
      i = end === -1 ? source.length : end + 2
    } else if (c === '"' || c === "'") {
      const s = quoted(source, i, false)
      literals.push(s.text)
      i = s.end
    } else if (c === '`') {
      const t = template(source, i)
      literals.push(t.text)
      i = t.end
    } else if (jsx && c === '<' && startsJsxTag(source, i)) {
      if (next === '>') {
        frames.push({ k: 'children' })
        i += 2
      } else {
        frames.push({ k: 'tag' })
        i++
      }
    } else if (c === '{') {
      top.depth++
      i++
    } else if (c === '}') {
      if (top.depth === 0) {
        if (frames.length > 1) frames.pop()
      } else {
        top.depth--
      }
      i++
    } else {
      i++
    }
  }
  return literals
}

// Tokens referenced by a .ts/.tsx source: every `$name` inside a string or
// template literal, including one inside a composite value such as
// `"solid 1px $border"`.
function codeTokens(file: string, source: string): string[] {
  return stringLiterals(source, file.endsWith('.tsx')).flatMap(tokensInText)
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
  const withoutFences = source.replace(/^[ \t]*```[\s\S]*?^[ \t]*```/gm, '')
  return jsxTags(withoutFences).flatMap(tokensInText)
}

function tokensIn(file: string, source: string): string[] {
  return file.endsWith('.mdx') ? mdxTokens(source) : codeTokens(file, source)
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

  it('does not end JSX text at a // inside it', () => {
    expect(
      undefinedTokens('page.tsx', '<p>See https://x</p><Text bg="$boder" />'),
    ).toEqual(['boder'])
  })

  it('does not treat a generic arrow as a JSX tag', () => {
    const generic = ['const id = <T,>(x: T) => x', "const v = '$boder'"].join(
      '\n',
    )
    expect(undefinedTokens('page.tsx', generic)).toEqual(['boder'])
    const bounded = [
      'const id = <T extends object>(x: T) => x',
      "const v = '$boder'",
    ].join('\n')
    expect(undefinedTokens('page.tsx', bounded)).toEqual(['boder'])
    const nested = [
      'const f = <T extends Array<number>>(x: T) => x',
      'const g = <F extends () => void,>(f: F) => f',
      "const v = '$boder'",
    ].join('\n')
    expect(undefinedTokens('page.tsx', nested)).toEqual(['boder'])
  })

  it('still reads a JSX tag whose text starts with a parenthesis', () => {
    expect(
      undefinedTokens('page.tsx', "<li>(see)</li>\nconst v = '$boder'"),
    ).toEqual(['boder'])
  })

  it('does not open a string at an apostrophe in JSX prose', () => {
    const tsx = ["<p>It's $notAToken here</p>", "const v = '$boder'"].join('\n')
    expect(undefinedTokens('page.tsx', tsx)).toEqual(['boder'])
  })

  it('still checks strings inside a JSX expression and a generic call', () => {
    expect(undefinedTokens('page.tsx', "<p>{'$boder'}</p>")).toEqual(['boder'])
    expect(
      undefinedTokens('page.tsx', "const [s] = useState<string>('$boder')"),
    ).toEqual(['boder'])
  })

  it('strips a fenced code block even when the fence is indented', () => {
    const mdx = [
      '1. Step one',
      '',
      '   ```jsx',
      '   <Text color="$notADefinedToken" />',
      '   ```',
      '',
      '<TableCell bg="$boder">a</TableCell>',
    ].join('\n')
    expect(undefinedTokens('page.mdx', mdx)).toEqual(['boder'])
  })
})
