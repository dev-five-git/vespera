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
