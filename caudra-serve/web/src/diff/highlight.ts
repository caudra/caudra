import { HighlightStyle, LanguageSupport, LRLanguage, type Language } from "@codemirror/language"
import { styleTags, Tag, tags } from "@lezer/highlight"

/** Syntax colours of the GitHub light and dark themes, which the former diff viewer used, so
 * strings and keywords stay distinct from the red and green rows. The file editor keeps its own. */
type Palette = { comment: string; keyword: string; constant: string; entity: string; string: string; regexp: string; variable: string; green: string; red: string }

export const LIGHT_SYNTAX: Palette = {
  comment: "#6a737d", keyword: "#d73a49", constant: "#005cc5", entity: "#6f42c1", string: "#032f62",
  regexp: "#032f62", variable: "#e36209", green: "#22863a", red: "#b31d28",
}
export const DARK_SYNTAX: Palette = {
  comment: "#6a737d", keyword: "#f97583", constant: "#79b8ff", entity: "#b392f0", string: "#9ecbff",
  regexp: "#dbedff", variable: "#ffab70", green: "#85e89d", red: "#fdaeb7",
}

/** A script's parameters and declared names, which the GitHub themes colour apart from other variables. */
export const parameterTag = Tag.define(tags.variableName)
export const declarationTag = Tag.define(tags.variableName)

const scriptTags = styleTags({
  "ParamList/VariableDefinition": parameterTag,
  "VariableDeclaration/VariableDefinition": declarationTag,
})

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

const tagged = new WeakMap<Language, LRLanguage>()

/** `support` with script parameters and declarations tagged for `diffHighlight`, leaving the
 * shared language the file editor uses untouched. */
export function diffLanguage(support: LanguageSupport): LanguageSupport {
  const { language } = support
  if (!(language instanceof LRLanguage)) return support
  let configured = tagged.get(language)
  if (!configured) tagged.set(language, configured = language.configure({ props: [scriptTags] }))
  return new LanguageSupport(configured, support.support)
}
