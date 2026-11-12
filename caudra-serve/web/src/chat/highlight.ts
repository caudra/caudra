import { createHighlighterCore } from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import { bundledLanguages, type BundledLanguage } from "shiki/langs"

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

export async function highlight(text: string, language: string) {
  const name = ALIASES[language] ?? language
  const lang = name in bundledLanguages ? (name as BundledLanguage) : "text"
  const instance = await highlighter
  if (lang !== "text") await instance.loadLanguage(bundledLanguages[lang]())
  return instance.codeToTokensWithThemes(text, {
    lang,
    themes: { light: "github-light", dark: "github-dark" },
    tokenizeMaxLineLength: 2000
  })
}
