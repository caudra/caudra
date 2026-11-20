import { HighlightStyle, LanguageSupport, LRLanguage } from "@codemirror/language"
import { tags } from "@lezer/highlight"

import { DARK_SYNTAX, declarationTag, LIGHT_SYNTAX, parameterTag, scriptTags, type Palette } from "@/highlight/syntax"

export { DARK_SYNTAX, LIGHT_SYNTAX }

const style = (palette: Palette) => HighlightStyle.define([
  { tag: tags.comment, color: palette.comment },
  { tag: [tags.keyword, tags.operator, tags.function(tags.punctuation), tags.special(tags.variableName)], color: palette.keyword },
  { tag: tags.derefOperator, color: "inherit" },
  { tag: [tags.self, tags.null, tags.atom, tags.bool, tags.number, tags.constant(tags.variableName), tags.standard(tags.variableName), declarationTag], color: palette.constant },
  { tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.macroName, tags.className, tags.typeName, tags.namespace, tags.labelName, tags.attributeName], color: palette.entity },
  { tag: tags.tagName, color: palette.green },
  { tag: [tags.string, tags.attributeValue, tags.url], color: palette.string },
  { tag: tags.regexp, color: palette.regexp },
  { tag: tags.escape, color: palette.green, fontWeight: "bold" },
  { tag: parameterTag, color: palette.variable },
  { tag: tags.heading, color: palette.constant, fontWeight: "bold" },
  { tag: tags.monospace, color: palette.constant },
  { tag: tags.quote, color: palette.green },
  { tag: tags.link, color: palette.string, textDecoration: "underline" },
  { tag: tags.emphasis, fontStyle: "italic" },
  { tag: tags.strong, fontWeight: "bold" },
  { tag: tags.strikethrough, textDecoration: "line-through" },
  { tag: tags.inserted, color: palette.green },
  { tag: [tags.deleted, tags.invalid], color: palette.red },
  { tag: tags.changed, color: palette.variable },
])

const LIGHT_STYLE = style(LIGHT_SYNTAX)
const DARK_STYLE = style(DARK_SYNTAX)

export const diffHighlight = (dark: boolean) => dark ? DARK_STYLE : LIGHT_STYLE

const tagged = new WeakMap<LanguageSupport, LanguageSupport>()

/** `support` with script parameters and declarations tagged for `diffHighlight`, leaving the
 * shared language the file editor uses untouched. The same `support` gives the same result. */
export function diffLanguage(support: LanguageSupport): LanguageSupport {
  const { language } = support
  if (!(language instanceof LRLanguage)) return support
  let configured = tagged.get(support)
  if (!configured) tagged.set(support, configured = new LanguageSupport(language.configure({ props: [scriptTags] }), support.support))
  return configured
}
