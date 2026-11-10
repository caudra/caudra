import type { FileChange } from "@/acp/changes"

export type ChangeNode<T extends { path: string } = FileChange> =
  | { kind: "directory"; name: string; path: string; children: ChangeNode<T>[] }
  | { kind: "file"; name: string; path: string; change: T }

export const MAY_MISS_EDITS = "Edits made by commands may be missing."

type Directory<T extends { path: string }> = Extract<ChangeNode<T>, { kind: "directory" }>

function order<T extends { path: string }>(a: ChangeNode<T>, b: ChangeNode<T>): number {
  return a.kind === b.kind ? a.name.localeCompare(b.name) : a.kind === "directory" ? -1 : 1
}

/** A directory holding only one directory shows as one row, `a/b`. */
function folded<T extends { path: string }>(node: ChangeNode<T>): ChangeNode<T> {
  if (node.kind === "file") return node
  const children = node.children.map(folded).toSorted(order)
  const [only] = children
  return children.length === 1 && only.kind === "directory"
    ? { ...only, name: `${node.name}/${only.name}` }
    : { ...node, children }
}

/** The changed files as a tree, directories first. */
export function changeTree<T extends { path: string }>(files: readonly T[]): ChangeNode<T>[] {
  const root: Directory<T> = { kind: "directory", name: "", path: "", children: [] }
  for (const change of files) {
    const parts = change.path.split("/").filter(Boolean)
    let directory = root
    for (const [index, name] of parts.slice(0, -1).entries()) {
      const path = parts.slice(0, index + 1).join("/")
      let next = directory.children.find(
        (child): child is Directory<T> => child.kind === "directory" && child.name === name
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
