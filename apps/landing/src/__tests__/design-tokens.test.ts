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

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((entry) => {
    const path = join(dir, entry)
    if (statSync(path).isDirectory()) return sourceFiles(path)
    return /\.(ts|tsx)$/.test(entry) ? [path] : []
  })
}

describe('design tokens', () => {
  it('only uses $tokens that devup.json defines', () => {
    const missing: string[] = []
    for (const file of sourceFiles(SRC_DIR)) {
      if (file.includes('__tests__')) continue
      const source = readFileSync(file, 'utf-8')
      for (const match of source.matchAll(/['"`]\$([A-Za-z][A-Za-z0-9]*)/g)) {
        if (!defined.has(match[1])) {
          missing.push(`${file.slice(APP_DIR.length + 1)}: $${match[1]}`)
        }
      }
    }
    expect(missing).toEqual([])
  })
})
