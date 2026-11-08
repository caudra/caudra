import type { FileChange } from "@/acp/changes"

export type ChangeNode =
  | { kind: "directory"; name: string; path: string; children: ChangeNode[] }
  | { kind: "file"; name: string; path: string; change: FileChange }

export const MAY_MISS_EDITS = "Edits made by commands may be missing."

type Directory = Extract<ChangeNode, { kind: "directory" }>

function order(a: ChangeNode, b: ChangeNode): number {
  return a.kind === b.kind ? a.name.localeCompare(b.name) : a.kind === "directory" ? -1 : 1
}

/** A directory holding only one directory shows as one row, `a/b`. */
function folded(node: ChangeNode): ChangeNode {
  if (node.kind === "file") return node
  const children = node.children.map(folded).toSorted(order)
  const [only] = children
  return children.length === 1 && only.kind === "directory"
    ? { ...only, name: `${node.name}/${only.name}` }
    : { ...node, children }
}

/** The turn's files as a tree, directories first. */
export function changeTree(files: readonly FileChange[]): ChangeNode[] {
  const root: Directory = { kind: "directory", name: "", path: "", children: [] }
  for (const change of files) {
    const parts = change.path.split("/").filter(Boolean)
    let directory = root
    for (const [index, name] of parts.slice(0, -1).entries()) {
      const path = parts.slice(0, index + 1).join("/")
      let next = directory.children.find(
        (child): child is Directory => child.kind === "directory" && child.name === name
      )
      if (!next) {
        next = { kind: "directory", name, path, children: [] }
        directory.children.push(next)
      }
      directory = next
    }
    directory.children.push({
      kind: "file",
      name: parts.at(-1) ?? change.path,
      path: change.path,
      change
    })
  }
  return root.children.map(folded).toSorted(order)
}

export function changeTotals(files: readonly FileChange[]): {
  additions: number
  deletions: number
} {
  return files.reduce(
    (sum, file) => ({
      additions: sum.additions + file.additions,
      deletions: sum.deletions + file.deletions
    }),
    { additions: 0, deletions: 0 }
  )
}
