import { useState, type ReactNode } from "react"
import { CheckIcon, CloudIcon, GitBranchIcon, PlusIcon, TagIcon } from "lucide-react"

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { GitRefs } from "@/workbench/schema"

/** Switch to a branch, or create one, at `from` or else the current commit.
 * An empty name asks for one. */
export type BranchChoice = { kind: "create"; name: string; from?: string } | { kind: "switch"; name: string }

type Item = { key: string; label: string; icon: ReactNode; detail?: string; pick: () => void }

const ICON = "size-4 shrink-0"
const MUTED_ICON = `${ICON} text-muted-foreground`

/** Local branches, then remote ones, filtered by what is typed. A name no
 * branch has offers to create it, at the current commit or at a branch,
 * remote branch or tag picked next. */
export function BranchPicker({ refs, close, choose }: { refs: GitRefs | null; close: () => void; choose: (choice: BranchChoice) => void }) {
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  /** The name of the branch to create, while the picker lists where it can start. */
  const [creating, setCreating] = useState<string | null>(null)
  const typed = query.trim()
  const matches = (name: string) => name.toLowerCase().includes(typed.toLowerCase())
  const remotes = refs?.remotes.filter(branch => !branch.name.endsWith("/HEAD")) ?? []
  const exists = refs?.branches.some(branch => branch.name === typed) ?? false
  const name = exists ? "" : typed
  const done = (choice: BranchChoice) => { close(); choose(choice) }
  const refItems = (pick: (ref: string) => void, tags: boolean): Item[] => [
    ...(refs?.branches ?? []).map(({ name: ref }) => ({ key: `branch:${ref}`, label: ref, icon: ref === refs?.current ? <CheckIcon className={ICON} /> : <GitBranchIcon className={MUTED_ICON} /> })),
    ...remotes.map(({ name: ref }) => ({ key: `remote:${ref}`, label: ref, icon: <CloudIcon className={MUTED_ICON} />, detail: "Remote branch" })),
    ...tags ? (refs?.tags ?? []).map(({ name: ref }) => ({ key: `tag:${ref}`, label: ref, icon: <TagIcon className={MUTED_ICON} />, detail: "Tag" })) : [],
  ].filter(item => matches(item.label)).map(item => ({ ...item, pick: () => pick(item.label) }))
  const items: Item[] = creating === null
    ? [
      { key: "create", label: name ? `Create branch "${name}"` : "Create new branch…", icon: <PlusIcon className={ICON} />, pick: () => done({ kind: "create", name }) },
      { key: "create-from", label: name ? `Create branch "${name}" from…` : "Create new branch from…", icon: <PlusIcon className={ICON} />, pick: () => { setCreating(name); setQuery(""); setSelection(0) } },
      ...refItems(branch => done({ kind: "switch", name: branch }), false),
    ]
    : refItems(from => done({ kind: "create", name: creating, from }), true)
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="workbench wb-picker flex max-h-[min(32rem,80dvh)] flex-col gap-3">
      <DialogHeader>
        <DialogTitle>{creating === null ? "Switch branch" : "Create branch from"}</DialogTitle>
        <DialogDescription>{creating === null ? "Pick a branch to switch to, or type a name to create one." : `Pick the branch, remote branch or tag ${creating ? `"${creating}"` : "the new branch"} starts at.`}</DialogDescription>
      </DialogHeader>
      <Input autoFocus aria-label={creating === null ? "Branch name" : "Start point"} placeholder={creating === null ? "Select a branch or type a new name" : "Select a branch or tag"}
        value={query} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false}
        onChange={event => { setQuery(event.target.value); setSelection(0) }}
        onKeyDown={event => {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setSelection(current => Math.max(0, Math.min(items.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)))) }
          if (event.key === "Enter") { event.preventDefault(); items[selection]?.pick() }
        }} />
      <div role="listbox" aria-label={creating === null ? "Branches" : "Start points"} className="min-h-0 overflow-auto overscroll-contain">
        {!refs && <p className="wb-empty">Loading branches…</p>}
        {items.map((item, index) => <button key={item.key} role="option" aria-selected={index === selection}
          className="flex min-h-8 w-full items-center gap-2 rounded px-2 text-left text-sm aria-selected:bg-accent hover:bg-accent" onClick={item.pick} onMouseEnter={() => setSelection(index)}>
          {item.icon}
          <span className="truncate">{item.label}</span>
          {item.detail && <span className="ml-auto shrink-0 text-xs text-muted-foreground">{item.detail}</span>}
        </button>)}
      </div>
    </DialogContent>
  </Dialog>
}
