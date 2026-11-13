import { createHighlighterCore } from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import { bundledLanguages, type BundledLanguage } from "shiki/langs"
import type { GrammarState, ThemedTokenWithVariants } from "shiki"

export const HIGHLIGHT_CACHE_ENTRIES = 32
export const HIGHLIGHT_CACHE_CHARS = 256 * 1024
export const HIGHLIGHT_BATCH_LINES = 32
const MAX_LINE_LENGTH = 2000
const THEMES = { light: "github-light", dark: "github-dark" }
const cache = new Map<string, ThemedTokenWithVariants[][]>()
let cacheChars = 0

const ALIASES: Record<string, string> = {
  js: "javascript",
  ts: "typescript",
  py: "python",
  rs: "rust",
  sh: "shellscript",
  bash: "shellscript",
  cu: "cpp",
  cuh: "cpp",
  cuda: "cpp"
}
const highlighter = createHighlighterCore({
  engine: createJavaScriptRegexEngine(),
  langs: [],
  themes: [import("shiki/themes/github-light.mjs"), import("shiki/themes/github-dark.mjs")]
})

async function grammar(language: string) {
  const name = ALIASES[language] ?? language
  const lang = name in bundledLanguages ? (name as BundledLanguage) : "text"
  const instance = await highlighter
  if (lang !== "text") await instance.loadLanguage(bundledLanguages[lang]())
  return { instance, lang }
}

function remember(key: string, lines: ThemedTokenWithVariants[][]) {
  if (key.length > HIGHLIGHT_CACHE_CHARS) return
  if (cache.delete(key)) cacheChars -= key.length
  cache.set(key, lines)
  cacheChars += key.length
  while (cache.size > HIGHLIGHT_CACHE_ENTRIES || cacheChars > HIGHLIGHT_CACHE_CHARS) {
    const oldest = cache.keys().next().value!
    cache.delete(oldest)
    cacheChars -= oldest.length
  }
}

export async function highlight(text: string, language: string) {
  const key = `${language}\0${Object.values(THEMES).join(",")}\0${text}`
  const found = cache.get(key)
  if (found) {
    remember(key, found)
    return found
  }
  const stream = await incrementalHighlight(language)
  const lines = (await stream.append(text))!
  remember(key, lines)
  return lines
}

/** State is captured before the unfinished line. An update may replace that
 * line, but never re-tokenizes a newline-terminated prefix. Both themes travel
 * in the same state, so switching theme changes CSS, not token layout. */
export async function incrementalHighlight(language: string) {
  const { instance, lang } = await grammar(language)
  const options = { lang, themes: THEMES, tokenizeMaxLineLength: MAX_LINE_LENGTH }
  let prefix = ""
  let lines: ThemedTokenWithVariants[][] = []
  let state: GrammarState | undefined
  let tokenizations = 0
  let fallback = false
  return {
    get tokenizations() { return tokenizations },
    async append(text: string, current = () => true): Promise<ThemedTokenWithVariants[][] | null> {
      if (!text.startsWith(prefix)) {
        prefix = ""
        lines = []
        state = undefined
      }
      if (fallback) {
        await new Promise<void>((resolve) => setTimeout(resolve, 0))
        return current() ? instance.codeToTokensWithThemes(text, options) : null
      }
      let batch = 0
      while (current()) {
        const end = text.indexOf("\n", prefix.length)
        const complete = end !== -1
        const source = text.slice(prefix.length, complete ? end : undefined).replace(/\r$/, "")
        const tokens = instance.codeToTokensWithThemes(source, { ...options, grammarState: state })
        tokenizations++
        const next = instance.getLastGrammarState(tokens)
        if (lang !== "text" && next === undefined) {
          fallback = true
          return instance.codeToTokensWithThemes(text, options)
        }
        for (const token of tokens[0]!) token.offset += prefix.length
        if (!complete) return [...lines, tokens[0]!]
        lines.push(tokens[0]!)
        prefix = text.slice(0, end + 1)
        state = next
        if (++batch === HIGHLIGHT_BATCH_LINES) {
          batch = 0
          await new Promise<void>((resolve) => setTimeout(resolve, 0))
        }
      }
      return null
    }
  }
}
