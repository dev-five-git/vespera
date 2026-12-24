// Writes `public/search.json`, the index the header search fetches, from the
// documentation pages. `dev` and `build` run it before Next, so the file is
// generated output: it is not tracked, and a copy in git would only go stale.
import { glob, readFile, writeFile } from 'node:fs/promises'

import remarkGfm from 'remark-gfm'
import remarkMdx from 'remark-mdx'
import remarkParse from 'remark-parse'
import { unified } from 'unified'

// The syntax @next/mdx reads the pages with (`next.config.ts`).
const mdx = unified().use(remarkParse).use(remarkGfm).use(remarkMdx)

const BLOCKS = new Set([
  'blockquote',
  'code',
  'heading',
  'list',
  'listItem',
  'mdxJsxFlowElement',
  'paragraph',
  'table',
])

// What a reader of the page sees of a syntax tree node, blocks on lines of
// their own.
function render(node) {
  // An `import` or a `{...}` expression.
  if (node.type.startsWith('mdx') && !node.children) return ''
  if (node.type === 'break') return '\n'
  const text = node.children?.map(render).join('') ?? node.value ?? ''
  if (node.type === 'tableCell') return `${text} `
  // One line for each row, of a Markdown table and of the `Table` component.
  if (node.type === 'tableRow' || node.name === 'TableRow') {
    return `\n${text.replace(/\s+/g, ' ')}\n`
  }
  return BLOCKS.has(node.type) ? `\n${text}\n` : text
}

function textOf(nodes) {
  return nodes
    .map(render)
    .join('')
    .split('\n')
    .map((line) => line.replace(/\s+/g, ' ').trim())
    .filter(Boolean)
    .join('\n')
}

const entries = []
for await (const file of glob('src/**/*.mdx')) {
  const { children } = mdx.parse(await readFile(file, 'utf-8'))
  const heading = children.findIndex(({ type }) => type === 'heading')
  if (heading === -1) {
    throw new Error(`${file}: no heading, so the search cannot list the page`)
  }
  entries.push({
    text: textOf(children.slice(heading + 1)),
    title: textOf([children[heading]]),
    url:
      '/' +
      file
        .replace(/\\/g, '/')
        .replace(/^src\/app\//, '')
        .replace(/\/\[\.\.\.[^\]]+\]\//, '/')
        .replace(/\.mdx$/, '')
        .replace(/\./g, '/'),
  })
}
if (entries.length === 0) {
  throw new Error('src/**/*.mdx: no documentation page to index')
}

// The search lists its results in this order, so it must not be the order of
// the directory, which differs between two machines.
entries.sort((a, b) => (a.url < b.url ? -1 : 1))

await writeFile('public/search.json', JSON.stringify(entries))
