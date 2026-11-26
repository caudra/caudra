import type { ElementContent, Root, RootContent } from "hast"

export const STREAM_WORD = "data-stream-word"
/** Elements whose text a component reads whole, or that draw it as code, math or a picture. */
const WHOLE_TAGS = new Set(["a", "annotation", "code", "math", "pre", "svg"])
const SPACES = /(\s+)/
const SPACE = /^\s/

function words(value: string): ElementContent[] {
  return value
    .split(SPACES)
    .filter((part) => part !== "")
    .map((part) =>
      SPACE.test(part)
        ? { type: "text", value: part }
        : { type: "element", tagName: "span", properties: { dataStreamWord: true }, children: [{ type: "text", value: part }] }
    )
}

function reveal(node: Root | RootContent) {
  if (node.type === "element" && WHOLE_TAGS.has(node.tagName)) return
  if (!("children" in node)) return
  node.children = (node.children as RootContent[]).flatMap((child): RootContent[] => {
    if (child.type === "text") return words(child.value)
    reveal(child)
    return [child]
  }) as typeof node.children
}

/** Wraps each word of streaming text in a span of its own, so a word appears
 * as it mounts while those before it keep their nodes. Text a component reads
 * whole, and code, math and pictures, stay as they are. */
export function rehypeStreamReveal() {
  return (tree: Root) => reveal(tree)
}
