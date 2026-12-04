import rehypeSanitize from 'rehype-sanitize'
import rehypeStringify from 'rehype-stringify'
import remarkParse from 'remark-parse'
import remarkRehype from 'remark-rehype'
import { unified } from 'unified'

// Elements whose boundaries separate text on the rendered page. The
// DOMParser document has no layout, so `innerText` would return bare
// `textContent` and fuse adjacent blocks ("Extractors" + "The ...").
const BLOCK_SELECTOR =
  'address,article,aside,blockquote,dd,details,dialog,div,dl,dt,figcaption,figure,footer,h1,h2,h3,h4,h5,h6,header,hr,li,main,nav,ol,p,pre,section,summary,table,tbody,thead,tfoot,tr,ul'

// Markdown to the plain text of its sanitized HTML.
export async function parseMarkdownToText(markdown: string): Promise<string> {
  const file = await unified()
    .use(remarkParse) // Convert into markdown AST
    .use(remarkRehype) // Transform to HTML AST
    .use(rehypeSanitize) // Sanitize HTML input
    .use(rehypeStringify) // Convert AST into serialized HTML
    .process(markdown)
  const dom = new DOMParser().parseFromString(file.value as string, 'text/html')
  for (const el of Array.from(dom.body.querySelectorAll(BLOCK_SELECTOR))) {
    el.before('\n')
    el.after('\n')
  }
  for (const el of Array.from(dom.body.querySelectorAll('br'))) {
    el.replaceWith('\n')
  }
  for (const el of Array.from(dom.body.querySelectorAll('td,th'))) {
    el.after(' ')
  }
  // One line per block, with inline whitespace collapsed like rendered text.
  return (dom.body.textContent ?? '')
    .split('\n')
    .map((line) => line.replace(/\s+/g, ' ').trim())
    .filter(Boolean)
    .join('\n')
}
