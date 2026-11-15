import type { Element, Root, RootContent, Text } from "hast"

export const DOING_LABEL = "In progress"
export const CANCELLED_LABEL = "Cancelled"

const MARKER = /^\[([o/-])\][ \t]+/
const LISTS = new Set(["ul", "ol"])

type TaskState = "doing" | "cancelled"

/** The text an item starts with, and the element it sits in: the item
 * itself in a tight list, its first paragraph in a loose one. */
function leadingText(item: Element): { holder: Element; text: Text } | null {
  const first = item.children.find(child => child.type !== "text" || child.value.trim() !== "")
  if (first?.type === "text") return { holder: item, text: first }
  if (first?.type !== "element" || first.tagName !== "p") return null
  const text = first.children[0]
  return text?.type === "text" ? { holder: first, text } : null
}

function withClass(element: Element, name: string) {
  const names = Array.isArray(element.properties.className) ? element.properties.className : []
  if (!names.includes(name)) element.properties.className = [...names, name]
}

/** Turns the item `[o]`, `[/]` or `[-]` opens into a task, drawn as GFM
 * draws `[ ]` and `[x]`, with its state on the item and its box. Returns
 * whether it did. */
function markTask(item: Element): boolean {
  const leading = leadingText(item)
  const marker = leading && MARKER.exec(leading.text.value)
  if (!leading || !marker) return false
  const state: TaskState = marker[1] === "-" ? "cancelled" : "doing"
  leading.text.value = leading.text.value.slice(marker[0].length)
  const box: Element = {
    type: "element",
    tagName: "input",
    properties: { type: "checkbox", disabled: true, checked: false, dataTaskState: state, ariaLabel: state === "doing" ? DOING_LABEL : CANCELLED_LABEL },
    children: [],
  }
  leading.holder.children.splice(leading.holder.children.indexOf(leading.text), 0, box, { type: "text", value: " " })
  withClass(item, "task-list-item")
  item.properties.dataTaskState = state
  return true
}

function visit(node: Root | RootContent) {
  if (!("children" in node)) return
  for (const child of node.children) {
    if (child.type === "element" && LISTS.has(child.tagName)) {
      const items = child.children.filter((item): item is Element => item.type === "element" && item.tagName === "li")
      if (items.map(markTask).some(Boolean)) withClass(child, "contains-task-list")
    }
    visit(child)
  }
}

/** Renders the task states GFM leaves as text: `[o]` and `[/]` in progress,
 * `[-]` cancelled. Runs after sanitizing, so the attributes it adds stay. */
export function rehypeTaskStates() {
  return (tree: Root) => visit(tree)
}
