import { createContext, useContext, useMemo } from "react"
import type { Element, Root, RootContent } from "hast"
import ReactMarkdown, { type Options } from "react-markdown"
import rehypeRaw from "rehype-raw"
import rehypeSanitize, { defaultSchema, type Options as Schema } from "rehype-sanitize"

import { COMPONENTS, MarkdownPlugins, REMARK_PLUGINS, TaskBox } from "#web/chat/markdown"
import { rehypeTaskStates } from "#web/chat/task-states"
import { rehypeHeadingIds } from "#web/chat/heading-ids"
import { rehypeSourceSpans } from "@/chat/source-spans"

const UNPREFIXED_IDS = { clobberPrefix: "" }
const MATH_CLASSES = ["math-inline", "math-display"]
const TaskOffset = createContext<number | null>(null)
export const TOGGLE_TASK = "Toggle task"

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
export default function HtmlMarkdown({ text, prefix, page = false, onTaskToggle }: { text: string; prefix: string; page?: boolean; onTaskToggle?: (offset: number) => void }) {
  const extraPlugins = useContext(MarkdownPlugins)
  const rehypePlugins = useMemo<Options["rehypePlugins"]>(
    () => [
      rehypeRaw, [rehypeSanitize, schemaFor(prefix)], prefixFootnoteLinks(prefix), rehypeTaskStates,
      ...(page ? [[rehypeHeadingIds, { prefix }], [rehypeSourceSpans, { base: 0 }]] satisfies Options["rehypePlugins"] : []),
      ...extraPlugins,
    ],
    [prefix, page, extraPlugins]
  )
  return (
    <ReactMarkdown
      remarkPlugins={REMARK_PLUGINS}
      remarkRehypeOptions={UNPREFIXED_IDS}
      rehypePlugins={rehypePlugins}
      components={onTaskToggle ? {
        ...COMPONENTS,
        li: ({ node, children, ...props }) => {
          const start = node?.position?.start.offset
          const marker = start === undefined ? null : /^(?:[-+*]|\d+[.)])\s+(\[[ xX]\])/.exec(text.slice(start))
          const offset = marker && start !== undefined ? start + marker[0].lastIndexOf("[") : null
          return <TaskOffset.Provider value={offset}><li {...props}>{children}</li></TaskOffset.Provider>
        },
        input: function TaskInput({ node: _node, ...props }) {
          const offset = useContext(TaskOffset)
          return <TaskBox {...props} disabled={offset === null} aria-label={props["aria-label"] ?? TOGGLE_TASK} className="pointer-coarse:min-h-11 pointer-coarse:min-w-11" onChange={() => { if (offset !== null) onTaskToggle(offset) }} />
        },
      } : COMPONENTS}
    >
      {text}
    </ReactMarkdown>
  )
}
