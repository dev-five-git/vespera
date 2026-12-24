import { statSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, test } from 'bun:test'

// README.md is the readme of the five published crates. crates.io resolves a
// relative link against `crates/<name>/` and docs.rs against its own page, so
// `./examples/third` is a dead link on both.
const ROOT = join(import.meta.dir, '..')
const REPOSITORY = 'https://github.com/dev-five-git/vespera/'

const prose = (await Bun.file(join(ROOT, 'README.md')).text()).replace(
  /^```.*?^```/gms,
  '',
)
const links = [...prose.matchAll(/\]\(([^)\s]+)/g)].map(([, link]) => link)

describe('links of README.md', () => {
  test('none is relative', () => {
    expect(links.length).toBeGreaterThan(20)
    expect(links.filter((link) => !/^(https?:\/\/|#)/.test(link))).toEqual([])
  })

  test('those into the repository name a file or a directory of it', () => {
    const paths = links.flatMap((link) =>
      link.startsWith(REPOSITORY)
        ? [...link.matchAll(/\/(blob|tree)\/main\/([^#]*)/g)]
        : [],
    )
    expect(paths.length).toBeGreaterThan(5)
    for (const [link, kind, path] of paths) {
      const isDirectory = statSync(join(ROOT, path)).isDirectory()
      expect([link, kind]).toEqual([link, isDirectory ? 'tree' : 'blob'])
    }
  })
})
