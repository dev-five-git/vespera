import rehypeSanitize from 'rehype-sanitize'
import rehypeStringify from 'rehype-stringify'
import remarkParse from 'remark-parse'
import remarkRehype from 'remark-rehype'
import { unified } from 'unified'

// Markdown to the plain text of its sanitized HTML.
export async function parseMarkdownToText(markdown: string): Promise<string> {
  const file = await unified()
    .use(remarkParse) // Convert into markdown AST
    .use(remarkRehype) // Transform to HTML AST
    .use(rehypeSanitize) // Sanitize HTML input
    .use(rehypeStringify) // Convert AST into serialized HTML
    .process(markdown)
  const dom = new DOMParser().parseFromString(file.value as string, 'text/html')
  return dom.body.innerText
}
