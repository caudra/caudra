import type { FileChange, TurnChanges } from "@/acp/changes"

export type ChangeNode<T extends { path: string } = FileChange> =
  | { kind: "directory"; name: string; path: string; children: ChangeNode<T>[] }
  | { kind: "file"; name: string; path: string; change: T }

const REPORTED_EDITS = "Only edits that tools report are listed."
export const ABOUT_CHANGES = "About these changes"
export const MAY_MISS_EDITS = `${REPORTED_EDITS} Commands, subagents, or code that ran this turn may have changed other files.`
const TOOL_LABELS: Record<string, readonly [string, string]> = {
  shell: ["shell command", "shell commands"],
  task: ["subagent", "subagents"],
  code: ["code snippet", "code snippets"],
  memory: ["memory operation", "memory operations"],
  plan: ["plan operation", "plan operations"],
  task_control: ["subagent control call", "subagent control calls"],
  browser: ["browser action", "browser actions"],
  // Transcripts from releases before hooks hold calls of the retired automation tool.
  automation: ["automation call", "automation calls"],
  image_generate: ["image generation call", "image generation calls"],
  send_message: ["message send", "message sends"],
  publish_message: ["message publication", "message publications"],
  work_assignment: ["work assignment call", "work assignment calls"],
  file_edit: ["file edit", "file edits"],
  file_write: ["file write", "file writes"],
  file_apply_patch: ["patch application", "patch applications"],
  // Structured batches name their children. Only legacy batches without entries appear here.
  batch: ["batch", "batches"]
}
const TOOL_LIST = new Intl.ListFormat("en", { style: "long", type: "conjunction" })

export function unreportedEditsExplanation(unreported: TurnChanges["unreportedBy"]): string {
  if (!unreported?.length) return MAY_MISS_EDITS
  const calls = unreported.map(({ tool, count }) => {
    const label = TOOL_LABELS[tool]?.[count === 1 ? 0 : 1] ?? `${count === 1 ? "call" : "calls"} to the ${tool} tool`
    return `${count} ${label}`
  })
  return `${REPORTED_EDITS} ${TOOL_LIST.format(calls)} ran this turn without reporting file edits. Any edits they made are not listed.`
}

export function changedFilesLabel(count: number, additions: number, deletions: number): string {
  return `${count} ${count === 1 ? "file" : "files"} changed (+${additions} −${deletions})`
}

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
