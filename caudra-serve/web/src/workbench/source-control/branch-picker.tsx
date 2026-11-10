import { useState } from "react"
import { CheckIcon, CloudIcon, GitBranchIcon, PlusIcon } from "lucide-react"

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import type { GitRefs } from "../schema"

type Choice = { kind: "create"; name: string } | { kind: "switch"; name: string }

/** Local branches, then remote ones, filtered by what is typed. A name no
 * branch has offers to create it. */
export function BranchPicker({ refs, close, choose }: { refs: GitRefs | null; close: () => void; choose: (choice: Choice) => void }) {
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  const typed = query.trim()
  const matches = (name: string) => name.toLowerCase().includes(typed.toLowerCase())
  const local = refs?.branches.filter(branch => matches(branch.name)) ?? []
  const remote = refs?.remotes.filter(branch => matches(branch.name) && !branch.name.endsWith("/HEAD")) ?? []
  const exists = refs?.branches.some(branch => branch.name === typed) ?? false
  const choices: (Choice & { remote?: boolean; label: string })[] = [
    { kind: "create", name: exists ? "" : typed, label: typed && !exists ? `Create branch "${typed}"` : "Create new branch…" },
    ...local.map(branch => ({ kind: "switch" as const, name: branch.name, label: branch.name })),
    ...remote.map(branch => ({ kind: "switch" as const, name: branch.name, label: branch.name, remote: true })),
  ]
  const pick = (index: number) => { const choice = choices[index]; if (choice) { close(); choose(choice) } }
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="workbench wb-picker flex max-h-[min(32rem,80dvh)] flex-col gap-3">
      <DialogHeader><DialogTitle>Switch branch</DialogTitle><DialogDescription>Pick a branch to switch to, or type a name to create one.</DialogDescription></DialogHeader>
      <Input autoFocus aria-label="Branch name" placeholder="Select a branch or type a new name" value={query} autoCapitalize="none" autoCorrect="off" spellCheck={false}
        onChange={event => { setQuery(event.target.value); setSelection(0) }}
        onKeyDown={event => {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setSelection(current => Math.max(0, Math.min(choices.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)))) }
          if (event.key === "Enter") { event.preventDefault(); pick(selection) }
        }} />
      <div role="listbox" aria-label="Branches" className="min-h-0 overflow-auto overscroll-contain">
        {!refs && <p className="wb-empty">Loading branches…</p>}
        {choices.map((choice, index) => <button key={`${choice.kind}:${choice.remote ? "remote" : "local"}:${choice.label}`} role="option" aria-selected={index === selection}
          className="flex min-h-8 w-full items-center gap-2 rounded px-2 text-left text-sm aria-selected:bg-accent hover:bg-accent" onClick={() => pick(index)} onMouseEnter={() => setSelection(index)}>
          {choice.kind === "create" ? <PlusIcon className="size-4 shrink-0" /> : choice.remote ? <CloudIcon className="size-4 shrink-0 text-muted-foreground" /> : choice.name === refs?.current ? <CheckIcon className="size-4 shrink-0" /> : <GitBranchIcon className="size-4 shrink-0 text-muted-foreground" />}
          <span className="truncate">{choice.label}</span>
          {choice.remote && <span className="ml-auto shrink-0 text-xs text-muted-foreground">Remote branch</span>}
        </button>)}
      </div>
    </DialogContent>
  </Dialog>
}
