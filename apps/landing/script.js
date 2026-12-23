// Writes `public/search.json`, the index the header search fetches, from the
// documentation pages. `dev` and `build` run it before Next, so the file is
// generated output: it is not tracked, and a copy in git would only go stale.
import { glob, readFile, writeFile } from 'node:fs/promises'

const entries = []
for await (const file of glob('src/**/*.mdx')) {
  const content = await readFile(file, 'utf-8')
  const heading = /^#+\s+(.*)/m.exec(content)
  if (!heading) {
    throw new Error(`${file}: no heading, so the search cannot list the page`)
  }
  entries.push({
    text: content.slice(heading.index),
    title: heading[1],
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

await writeFile('public/search.json', JSON.stringify(entries))
