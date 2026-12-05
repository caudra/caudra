import { createHighlighterCore } from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import { bundledLanguages, type BundledLanguage } from "shiki/langs"
import type { GrammarState, ThemedTokenWithVariants } from "shiki"

import { closes, openedBy, type Heredoc } from "@/highlight/heredoc"

export const HIGHLIGHT_CACHE_ENTRIES = 32
export const HIGHLIGHT_CACHE_CHARS = 256 * 1024
export const HIGHLIGHT_BATCH_LINES = 32
const MAX_LINE_LENGTH = 2000
const THEMES = { light: "github-light", dark: "github-dark" }
const SHELL = "shellscript"
const PLAIN = "text"
const cache = new Map<string, ThemedTokenWithVariants[][]>()
let cacheChars = 0

const ALIASES: Record<string, string> = {
  js: "javascript",
  ts: "typescript",
  py: "python",
  rs: "rust",
  mk: "make",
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
  const lang = name in bundledLanguages ? (name as BundledLanguage) : PLAIN
  const instance = await highlighter
  if (lang !== PLAIN) await instance.loadLanguage(bundledLanguages[lang]())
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

interface OpenHeredoc {
  opening: Heredoc
  /** The body's grammar, or null when the shell grammar colours it. */
  lang: string | null
  state?: GrammarState
}

/** A heredoc with its body's grammar loaded. A body whose grammar is unknown
 * or fails to load stays shell. */
async function opened(opening: Heredoc): Promise<OpenHeredoc> {
  const loaded = opening.language && await grammar(opening.language).then(({ lang }) => lang, () => null)
  return { opening, lang: loaded && loaded !== PLAIN ? loaded : null }
}

/** State is captured before the unfinished line. An update may replace that
 * line, but never re-tokenizes a newline-terminated prefix. Both themes travel
 * in the same state, so switching theme changes CSS, not token layout.
 *
 * Shell lines that open a heredoc colour its body in the language it feeds,
 * like the TUI: the shell grammar still reads every body line, so it is where
 * it should be once the delimiter ends the body. */
export async function incrementalHighlight(language: string) {
  const { instance, lang } = await grammar(language)
  const options = { lang, themes: THEMES, tokenizeMaxLineLength: MAX_LINE_LENGTH }
  const shell = lang !== PLAIN && instance.getLanguage(lang).name === SHELL
  let prefix = ""
  let lines: ThemedTokenWithVariants[][] = []
  let state: GrammarState | undefined
  let heredoc: OpenHeredoc | null = null
  let tokenizations = 0
  let fallback = false
  function tokenize(source: string, grammarLang: string, grammarState: GrammarState | undefined) {
    const tokens = instance.codeToTokensWithThemes(source, { ...options, lang: grammarLang, grammarState })
    tokenizations++
    return { line: tokens[0]!, next: instance.getLastGrammarState(tokens) }
  }
  return {
    get tokenizations() { return tokenizations },
    async append(text: string, current = () => true): Promise<ThemedTokenWithVariants[][] | null> {
      if (!text.startsWith(prefix)) {
        prefix = ""
        lines = []
        state = undefined
        heredoc = null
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
        const outer = tokenize(source, lang, state)
        const body = heredoc && !closes(heredoc.opening, source) ? heredoc : null
        const inner = body?.lang ? tokenize(source, body.lang, body.state) : null
        if (lang !== PLAIN && (outer.next === undefined || (inner && inner.next === undefined))) {
          fallback = true
          return instance.codeToTokensWithThemes(text, options)
        }
        const line = (inner ?? outer).line
        for (const token of line) token.offset += prefix.length
        if (!complete) return [...lines, line]
        if (body) body.state = inner?.next
        else if (shell) {
          const opening = openedBy(source)
          const next = opening && await opened(opening)
          if (opening && !current()) return null
          heredoc = next
        }
        lines.push(line)
        prefix = text.slice(0, end + 1)
        state = outer.next
        if (++batch === HIGHLIGHT_BATCH_LINES) {
          batch = 0
          await new Promise<void>((resolve) => setTimeout(resolve, 0))
        }
      }
      return null
    }
  }
}
