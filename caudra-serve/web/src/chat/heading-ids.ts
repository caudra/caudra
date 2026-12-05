import type { Element, Root, RootContent } from "hast"

const HEADINGS = new Set(["h1", "h2", "h3", "h4", "h5", "h6"])
/** What GitHub drops from a heading's text to make its anchor: anything but letters, marks,
 * digits, connectors such as `_`, hyphens and spaces. */
const DROPPED = /[^\p{L}\p{M}\p{N}\p{Pc} -]/gu

/** Gives anchors as GitHub does: each heading's text, lowercased, without punctuation, spaces
 * as hyphens, and a repeat numbered after the first as `-1`, `-2` and on. */
export function slugger(): (text: string) => string {
  const taken = new Map<string, number>()
  return (text) => {
    const slug = text.toLowerCase().replace(DROPPED, "").replaceAll(" ", "-")
    let unique = slug
    while (taken.has(unique)) {
      const count = taken.get(slug)! + 1
      taken.set(slug, count)
      unique = `${slug}-${count}`
    }
    taken.set(unique, 0)
    return unique
  }
}

function textOf(node: Root | RootContent): string {
  if (node.type === "text") return node.value
  return "children" in node ? node.children.map(textOf).join("") : ""
}

function headings(node: Root | RootContent, found: Element[]): Element[] {
  if (node.type === "element" && HEADINGS.has(node.tagName)) found.push(node)
  else if ("children" in node) for (const child of node.children) headings(child, found)
  return found
}

/** Gives each heading that has no id one from its text, GitHub's, under `prefix`, so a link to
 * `#install` finds the heading "Install" as it does on GitHub. Runs after the sanitizer, which
 * would otherwise prefix the id again. */
export function rehypeHeadingIds({ prefix }: { prefix: string }) {
  return (tree: Root) => {
    const slug = slugger()
    for (const heading of headings(tree, [])) {
      const id = slug(textOf(heading))
      if (heading.properties.id === undefined && id) heading.properties.id = `${prefix}${id}`
    }
  }
}
