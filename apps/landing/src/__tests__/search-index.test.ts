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

import { afterAll, describe, expect, it, setDefaultTimeout } from 'bun:test'

import { SIDE_MENU_ITEMS } from '@/constants'
import {
  documentationModuleName,
  getDocumentationPagePaths,
} from '@/lib/documentation-pages'

// Every test starts a `node` that parses pages: seconds on a busy machine.
setDefaultTimeout(60_000)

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

  it('holds exactly the documentation pages', () => {
    const { exitCode, index } = generate('pages', (docs) =>
      cpSync(join(LANDING, DOCS), docs, { recursive: true }),
    )
    expect(exitCode).toBe(0)

    const pages = getDocumentationPagePaths(SIDE_MENU_ITEMS.documentation)
    const entries = index()
    // The results are listed in the order of the index: sorted, not the order
    // of the directory, which differs between two machines.
    expect(entries.map(({ url }) => url)).toEqual(
      pages.map((path) => `/documentation/${path.join('/')}`).sort(),
    )
    for (const path of pages) {
      const source = readFileSync(
        join(LANDING, DOCS, `${documentationModuleName(path)}.mdx`),
        'utf-8',
      )
      const { title, text } = entries.find(
        ({ url }) => url === `/documentation/${path.join('/')}`,
      )!
      expect(/^# (.+)/m.exec(source)![1].replaceAll('`', '')).toBe(title)
      expect(text).not.toBe('')
      expect(text).not.toMatch(/<\/?Table|^```/m)
    }
  })

  it('holds what a reader sees of a page, a line for each block', () => {
    const { exitCode, index } = generate('syntax', (docs) =>
      writeFileSync(
        join(docs, 'page.mdx'),
        `import {
  Table,
  TableCell,
} from '@/components/mdx/components/Table'

# \`Json<T>\` & **friends**

The [body](/documentation/overview) of a *paragraph*,
on two lines\\
and after a break. {/* not shown */}

* alpha
* beta \`#[route]\`

\`\`\`rust
fn main() {

    run(1,   2);
}
\`\`\`

<Table>
  <TableRow>
    <TableCell>\`Path<T>\`</TableCell>
    <TableCell>a [link](#x)</TableCell>
  </TableRow>
  <TableRow>
    <TableCell></TableCell>
    <TableCell>last</TableCell>
  </TableRow>
</Table>

| Mode | Cost |
|---|---|
| \`SYNC\` | 3 |
`,
      ),
    )
    expect(exitCode).toBe(0)
    expect(index()).toEqual([
      {
        title: 'Json<T> & friends',
        text: [
          'The body of a paragraph,',
          'on two lines',
          'and after a break.',
          'alpha',
          'beta #[route]',
          'fn main() {',
          'run(1, 2);',
          '}',
          'Path<T> a link',
          'last',
          'Mode Cost',
          'SYNC 3',
        ].join('\n'),
        url: '/documentation/page',
      },
    ])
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
