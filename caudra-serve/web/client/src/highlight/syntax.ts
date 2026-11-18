import { styleTags, Tag, tags } from "@lezer/highlight"

/** Syntax colours of the GitHub light and dark themes, which the former diff viewer used, so
 * strings and keywords stay distinct from the red and green rows. The file editor keeps its own. */
export type Palette = { comment: string; keyword: string; constant: string; entity: string; string: string; regexp: string; variable: string; green: string; red: string }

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

export const scriptTags = styleTags({
  "ParamList/VariableDefinition": parameterTag,
  "VariableDeclaration/VariableDefinition": declarationTag,
})
