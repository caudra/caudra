import { useMemo } from "react"
import type { Element, Root, RootContent } from "hast"
import ReactMarkdown, { type Options } from "react-markdown"
import rehypeRaw from "rehype-raw"
import rehypeSanitize, { defaultSchema, type Options as Schema } from "rehype-sanitize"

import { COMPONENTS, REMARK_PLUGINS } from "@/chat/markdown"

const UNPREFIXED_IDS = { clobberPrefix: "" }
const MATH_CLASSES = ["math-inline", "math-display"]

/** GitHub's allow-list, with the classes remark-math gives `code` and ids
 * under `prefix`. */
function schemaFor(prefix: string): Schema {
  return {
    ...defaultSchema,
    clobberPrefix: prefix,
    attributes: { ...defaultSchema.attributes, code: [["className", /^language-./, ...MATH_CLASSES]] },
  }
}

function isFootnoteLink(node: Element): boolean {
  return node.tagName === "a" && ("dataFootnoteRef" in node.properties || "dataFootnoteBackref" in node.properties)
}

/** Points footnote links at the ids the sanitizer prefixed, as GitHub's own
 * script does. */
function prefixFootnoteLinks(prefix: string) {
  const visit = (node: Root | RootContent) => {
    if (node.type === "element" && isFootnoteLink(node)) {
      const href = node.properties.href
      if (typeof href === "string" && href.startsWith("#")) node.properties.href = `#${prefix}${href.slice(1)}`
    }
    if ("children" in node) node.children.forEach(visit)
  }
  return () => visit
}

/** Markdown with the HTML in it parsed and cut down to GitHub's allow-list.
 * Its own module, so the HTML parser loads only for a document that asks. */
export default function HtmlMarkdown({ text, prefix }: { text: string; prefix: string }) {
  const rehypePlugins = useMemo<Options["rehypePlugins"]>(
    () => [rehypeRaw, [rehypeSanitize, schemaFor(prefix)], prefixFootnoteLinks(prefix)],
    [prefix]
  )
  return (
    <ReactMarkdown
      remarkPlugins={REMARK_PLUGINS}
      remarkRehypeOptions={UNPREFIXED_IDS}
      rehypePlugins={rehypePlugins}
      components={COMPONENTS}
    >
      {text}
    </ReactMarkdown>
  )
}
