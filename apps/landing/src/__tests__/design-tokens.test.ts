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

// A .ts/.tsx source is first run through Bun's own parser, which strips types,
// generics and JSX syntax, so no TypeScript or JSX syntax is guessed at here
// (`<T extends { id: string }>(x: T) => x` is a type parameter list, `<p>` an
// element). What is left is JavaScript, whose string literals are the source's
// string literals. JSX text children become string literals too, so a `$name`
// written as JSX prose is checked. `deadCodeElimination: false` keeps a bare
// JSX expression statement, which Bun would otherwise drop as pure.
function transpiled(file: string, source: string): string {
  return new Bun.Transpiler({
    loader: file.endsWith('.tsx') ? 'tsx' : 'ts',
    deadCodeElimination: false,
    treeShaking: false,
  }).transformSync(source)
}

// After one of these tokens (or `return` and friends), a `/` starts a regex
// literal rather than a division, so a quote inside it is not a string.
const REGEX_AFTER =
  /^(?:[(,=:[!&|?{};]|return|typeof|case|throw|void|delete|in|of|yield|await)$/

function regexAllowed(last: string): boolean {
  return last === '' || REGEX_AFTER.test(last)
}

// The body of a quoted literal starting at `i`, and the index after its
// closing quote. A string cannot span lines, so an unmatched quote ends there.
function quoted(js: string, i: number): { text: string; end: number } {
  const q = js[i]
  let j = i + 1
  while (j < js.length && js[j] !== q && js[j] !== '\n') {
    j += js[j] === '\\' ? 2 : 1
  }
  return { text: js.slice(i + 1, j), end: j + 1 }
}

// The index after the regex literal starting at `i`. A `/` inside a `[...]`
// class does not close it, and an unterminated one ends at its line.
function regexEnd(js: string, i: number): number {
  let inClass = false
  let j = i + 1
  while (j < js.length && js[j] !== '\n') {
    const c = js[j]
    if (c === '\\') j++
    else if (inClass) {
      if (c === ']') inClass = false
    } else if (c === '[') inClass = true
    else if (c === '/') return j + 1
    j++
  }
  return j
}

// The text of a template literal starting at `i`, and the index after its
// closing backtick. Each `${...}` is code: it is scanned into `literals` and
// blanked out of the text.
function template(
  js: string,
  i: number,
  literals: string[],
): { text: string; end: number } {
  let text = ''
  let j = i + 1
  while (j < js.length && js[j] !== '`') {
    if (js[j] === '\\') {
      text += js.slice(j, j + 2)
      j += 2
    } else if (js[j] === '$' && js[j + 1] === '{') {
      j = scanCode(js, j + 2, true, literals)
      text += ' '
    } else {
      text += js[j]
      j++
    }
  }
  return { text, end: j + 1 }
}

// Scans JavaScript from `start`, pushing the text of every string and template
// literal into `literals`. Comments are skipped. With `inTemplate`, it stops
// after the `}` closing a `${` and returns the index after it; otherwise it
// returns the source length.
function scanCode(
  js: string,
  start: number,
  inTemplate: boolean,
  literals: string[],
): number {
  let depth = 0
  // The previous significant token: a punctuator, `literal`, or a word.
  let last = ''
  let i = start
  while (i < js.length) {
    const c = js[i]
    const next = js[i + 1]
    if (/\s/.test(c)) {
      i++
    } else if (c === '/' && next === '/') {
      const end = js.indexOf('\n', i)
      i = end === -1 ? js.length : end
    } else if (c === '/' && next === '*') {
      const end = js.indexOf('*/', i + 2)
      i = end === -1 ? js.length : end + 2
    } else if (c === '"' || c === "'") {
      const s = quoted(js, i)
      literals.push(s.text)
      i = s.end
      last = 'literal'
    } else if (c === '`') {
      const t = template(js, i, literals)
      literals.push(t.text)
      i = t.end
      last = 'literal'
    } else if (c === '/' && regexAllowed(last)) {
      i = regexEnd(js, i)
      last = 'literal'
    } else if (c === '{') {
      depth++
      i++
      last = c
    } else if (c === '}') {
      if (inTemplate && depth === 0) return i + 1
      depth = Math.max(0, depth - 1)
      i++
      last = c
    } else if (/[\w$]/.test(c)) {
      let j = i
      while (j < js.length && /[\w$]/.test(js[j])) j++
      last = js.slice(i, j)
      i = j
    } else {
      i++
      last = c
    }
  }
  return js.length
}

// Tokens referenced by a .ts/.tsx source: every `$name` inside a string or
// template literal of the transpiled source, including one inside a composite
// value such as `"solid 1px $border"`. A `$name` identifier (`const $el`) or
// one in a comment is not a token.
function codeTokens(file: string, source: string): string[] {
  const literals: string[] = []
  scanCode(transpiled(file, source), 0, false, literals)
  return literals.flatMap(tokensInText)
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

  it('hands JSX text containing // to the scanner inside a string literal', () => {
    // The transpiler turns JSX text into a string literal, so a `//` in prose
    // is never read as a comment: the scanner's comment branch cannot see it.
    // Pinned on the transformSync output, since the printer breaks the
    // element's object literal across lines and no single-line probe can sit
    // after the literal.
    expect(transpiled('page.tsx', '<p>See https://x</p>')).toContain(
      'children: "See https://x"',
    )
    expect(
      undefinedTokens(
        'page.tsx',
        '<>\n  <p>See https://x</p>\n  <Text bg="$boder" />\n</>',
      ),
    ).toEqual(['boder'])
  })

  it.each([
    ['a comma', 'const id = <T,>(x: T) => x'],
    [
      'an object-literal bound',
      'const f = <T extends { id: string }>(x: T) => x',
    ],
    [
      'a string-literal bound',
      "const f = <K extends 'light' | 'dark'>(x: K) => x",
    ],
    [
      'a newline in the type parameters',
      'const f = <T\n  extends object>(x: T) => x',
    ],
    ['a plain bound', 'const f = <T extends object>(x: T) => x'],
    ['a generic bound', 'const f = <T extends Array<number>>(x: T) => x'],
    [
      'an arrow bound with a comma',
      'const g = <F extends () => void,>(f: F) => f',
    ],
  ])('does not treat a generic arrow with %s as a JSX tag', (_name, head) => {
    expect(
      undefinedTokens('page.tsx', [head, "const v = '$boder'"].join('\n')),
    ).toEqual(['boder'])
  })

  it('still reads a JSX tag whose text starts with a parenthesis', () => {
    expect(
      undefinedTokens('page.tsx', "<li>(see)</li>\nconst v = '$boder'"),
    ).toEqual(['boder'])
  })

  it('hands an apostrophe in JSX prose to the scanner inside a double-quoted literal', () => {
    // Pinned on the transformSync output rather than by a probe: the printer
    // breaks the element's object literal across lines, so no `$name` can sit
    // on the same output line after the prose, and a scanner mutation that
    // ends a quote at a `'` would not reach the probe.
    expect(transpiled('page.tsx', "<p>It's plain prose</p>")).toContain(
      'children: "It\'s plain prose"',
    )
    expect(
      undefinedTokens(
        'page.tsx',
        "<p>It's plain prose</p>\nconst v = '$boder'",
      ),
    ).toEqual(['boder'])
  })

  it('checks a $name written as JSX prose', () => {
    expect(undefinedTokens('page.tsx', '<p>Use $boder here</p>')).toEqual([
      'boder',
    ])
  })

  it('does not let a quote inside a regex literal hide a later string', () => {
    // The regex, a division and the probe share one output line: the quote in
    // the regex must not open a string that swallows the `$boder` after it.
    expect(
      undefinedTokens('page.tsx', "const v = f(/\"/g, a / b / c, '$boder')"),
    ).toEqual(['boder'])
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
