// Escapes every regular-expression metacharacter so a raw search query is
// matched literally (`?`, `(`, `[`, `\`, `.`, `*` ... are ordinary text).
export function escapeRegExp(text: string) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

// Splits `content` into alternating literal text and matches of `query`
// (case-insensitive). The matches are the odd entries, as with
// `String.prototype.split` on a capturing regular expression.
export function splitByQuery(content: string, query: string): string[] {
  if (!query) return [content]
  return content.split(new RegExp(`(${escapeRegExp(query)})`, 'gi'))
}

// How much of the line before a match is shown, and how much text in all: the
// results panel cuts it off after six lines.
const EXCERPT_LEAD = 100
const EXCERPT_LENGTH = 1000

// The part of a page's `text` that shows why it matches `query`: from the line
// of the first match on, or, far into a long line, from a word shortly before
// it. The start of the page when only its title matches.
export function excerpt(text: string, query: string): string {
  const match = new RegExp(escapeRegExp(query), 'i').exec(text)?.index ?? 0
  const line = text.lastIndexOf('\n', match) + 1
  const start = Math.max(line, text.lastIndexOf(' ', match - EXCERPT_LEAD) + 1)
  return (start > line ? '… ' : '') + text.slice(start, start + EXCERPT_LENGTH)
}
