import type { LanguageSupport } from "@codemirror/language"

/** The syntax support for `path` by its extension, loaded on demand; none when unknown. */
export async function language(path: string): Promise<LanguageSupport | null> {
  const extension = path.split(".").at(-1)?.toLowerCase()
  switch (extension) {
    case "js": case "jsx": case "mjs": case "ts": case "tsx":
      return (await import("@codemirror/lang-javascript")).javascript({ jsx: extension.endsWith("x"), typescript: extension === "ts" || extension === "tsx" })
    case "rs": return (await import("@codemirror/lang-rust")).rust()
    case "json": return (await import("@codemirror/lang-json")).json()
    case "py": return (await import("@codemirror/lang-python")).python()
    case "md": case "mdx": return (await import("@codemirror/lang-markdown")).markdown()
    case "css": return (await import("@codemirror/lang-css")).css()
    case "html": case "htm": return (await import("@codemirror/lang-html")).html()
    default: return null
  }
}
