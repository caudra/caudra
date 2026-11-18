import type { SearchQuery } from "@/integrations/schema"

export const MAX_SEARCH_VALUES = 10
export const MAX_SEARCH_TEXT = 200
export const SEARCH_VALUES_ERROR = "Use at most 10 labels and authors in a search."
export const SEARCH_TEXT_ERROR = "Search text and filter values can contain at most 200 characters."
export const SEARCH_QUOTE_ERROR = "Close the quoted search value."
export type SearchFilters = Pick<SearchQuery, "text" | "labels" | "exclude_labels" | "author" | "draft" | "review" | "checks">
export type Qualifier = "label" | "-label" | "author" | "draft" | "review" | "checks"
const REVIEWS = ["none", "required", "approved", "changes_requested"] as const
const CHECKS = ["pending", "success", "failure"] as const
const opensQuote = (char: string, previous: string | undefined) => (char === '"' || char === "'") && (!previous || previous === ":" || previous === ",")

function split(source: string, comma = false): { tokens: string[]; closed: boolean } {
  const tokens: string[] = []
  let token = ""
  let quote = ""
  let escaped = false
  for (const char of source) {
    if (escaped) { token += char; escaped = false; continue }
    if (char === "\\" && quote) { token += char; escaped = true; continue }
    if (quote) { token += char; if (char === quote) quote = ""; continue }
    if (opensQuote(char, token.at(-1))) { quote = char; token += char; continue }
    if (comma ? char === "," : /\s/.test(char)) { if (token) tokens.push(token); token = "" } else token += char
  }
  if (token) tokens.push(token)
  return { tokens, closed: !quote }
}

function unquote(source: string): string {
  let value = ""
  let quote = ""
  let escaped = false
  for (let index = 0; index < source.length; index++) {
    const char = source[index]!
    if (escaped) { value += char; escaped = false }
    else if (char === "\\" && quote) escaped = true
    else if (quote && char === quote) quote = ""
    else if (!quote && opensQuote(char, source[index - 1])) quote = char
    else value += char
  }
  return value
}

export function parseSearch(source: string): { filters: SearchFilters; error: string | null } {
  const filters: SearchFilters = { text: "", labels: [], exclude_labels: [], author: null, draft: null, review: null, checks: null }
  const text: string[] = []
  const { tokens, closed } = split(source)
  for (const token of tokens) {
    const match = /^(label|-label|author|draft|review|checks):(.+)$/.exec(token)
    const key = match?.[1]
    const raw = match?.[2] ?? ""
    const value = unquote(raw)
    const review = REVIEWS.find(item => item === value)
    const checks = CHECKS.find(item => item === value)
    if (key === "label" || key === "-label") filters[key === "label" ? "labels" : "exclude_labels"].push(...split(raw, true).tokens.map(unquote).filter(Boolean))
    else if (key === "author" && value) filters.author = value
    else if (key === "draft" && ["true", "false"].includes(value)) filters.draft = value === "true"
    else if (key === "review" && review) filters.review = review
    else if (key === "checks" && checks) filters.checks = checks
    else text.push(unquote(token))
  }
  filters.text = text.join(" ")
  filters.labels = [...new Set(filters.labels)]
  filters.exclude_labels = [...new Set(filters.exclude_labels)]
  const values = [...filters.labels, ...filters.exclude_labels, ...(filters.author ? [filters.author] : [])]
  const error = !closed ? SEARCH_QUOTE_ERROR : values.length > MAX_SEARCH_VALUES ? SEARCH_VALUES_ERROR : [...values, filters.text].some(value => [...value].length > MAX_SEARCH_TEXT) ? SEARCH_TEXT_ERROR : null
  return { filters, error }
}

export function rewriteQualifier(source: string, key: Qualifier, values: string[]): string {
  const tokens = split(source).tokens.filter(token => !token.startsWith(`${key}:`))
  if (values.length) tokens.push(`${key}:${values.map(value => /[\s,"'\\]/.test(value) ? JSON.stringify(value) : value).join(",")}`)
  return tokens.join(" ")
}
