import { LanguageDescription, type LanguageSupport } from "@codemirror/language"

/** The syntax support for `path` by its file name or extension, loaded on demand; none when unknown. */
export async function language(path: string): Promise<LanguageSupport | null> {
  const { languages } = await import("@codemirror/language-data")
  const name = path.split("/").at(-1) ?? path
  const description = LanguageDescription.matchFilename(languages, name) ?? LanguageDescription.matchFilename(languages, name.toLowerCase())
  return description ? await description.load() : null
}
