import { useRef, useState } from "react"
import { ArrowDownIcon, ArrowUpIcon, GitBranchIcon, MinusIcon, PlusIcon, RotateCcwIcon } from "lucide-react"

import type { DiffTarget } from "@/center/model"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { dirty, errorMessage } from "./model"
import { useOpenInTab } from "./open"
import { worktreeRefOf } from "./use-worktree"

const GROUPS = [{ key: "conflicts", label: "Merge Changes" }, { key: "staged", label: "Staged" }, { key: "unstaged", label: "Changes" }, { key: "untracked", label: "Untracked" }] as const
const MAX_PATHS = 1000

/** The worktree's branch and changed files. A click opens a file's diff in the preview tab, a double click keeps it open. */
export function Changes({ hosted: { worktree, workbench, client } }: { hosted: HostedWorkbench }) {
  const openInTab = useOpenInTab()
  const [message, setMessage] = useState("")
  const [busy, setBusy] = useState(false)
  const lock = useRef(false)
  const [output, setOutput] = useState<{ text: string; failed: boolean } | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const status = workbench.status
  const choose = (path: string, target: DiffTarget, pin = false) => openInTab.diff(worktreeRefOf(worktree), path, target, { pin })
  const run = async (task: () => Promise<void>, changed?: ReadonlySet<string>) => {
    if (lock.current) return
    lock.current = true
    setBusy(true)
    setOutput(null)
    try { await task() } catch (error) { setOutput({ failed: true, text: errorMessage(error) }) }
    finally { await workbench.settle(changed); setBusy(false); lock.current = false }
  }
  const mutate = async (operation: "stage" | "unstage" | "discard", paths: string[]) => {
    for (let offset = 0; offset < paths.length; offset += MAX_PATHS) await client[operation](paths.slice(offset, offset + MAX_PATHS))
  }
  const discard = (paths: string[]) => setAction({
    title: "Discard changes from disk?", description: `Discard changes to ${paths.length === 1 ? paths[0] : `${paths.length} files`}. Tracked files return to their staged contents. Untracked files are deleted. This cannot be undone.`, action: "Discard", destructive: true,
    run: async () => { await run(() => mutate("discard", paths), new Set(paths)) },
  })
  const command = (operation: "commit" | "push" | "pull") => run(async () => {
    const result = operation === "commit" ? await client.commit(message) : await client[operation]()
    setOutput({ failed: false, text: [result.stdout, result.stderr, result.truncated ? "Output truncated." : ""].filter(Boolean).join("\n") || `${operation === "commit" ? "Commit" : operation === "push" ? "Push" : "Pull"} completed.` })
    if (operation === "commit") setMessage("")
  })
  return <div className="flex min-h-0 flex-1 flex-col" data-testid="workbench-changes">
    <div className="flex min-h-11 shrink-0 items-center gap-2 border-b px-3 text-xs">
      <GitBranchIcon className="size-4 shrink-0" /><span className="min-w-0 flex-1 truncate" title={status?.branch ?? "Detached HEAD"}>{status?.branch ?? "Detached HEAD"}</span>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Pull branch" disabled={busy} onClick={() => { void command("pull") }}><ArrowDownIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Push branch" disabled={busy} onClick={() => { void command("push") }}><ArrowUpIcon /></Button>
    </div>
    <div className="min-h-0 flex-1 overflow-auto overscroll-contain">
      <form className="space-y-2 border-b p-3" onSubmit={event => { event.preventDefault(); if (message.trim() && status?.staged.length) void command("commit") }}>
        <Textarea aria-label="Commit message" placeholder="Commit message" value={message} onChange={event => setMessage(event.target.value)} disabled={busy} className="min-h-20" onKeyDown={event => { if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); event.currentTarget.form?.requestSubmit() } }} />
        <Button type="submit" className="min-h-11 w-full" disabled={busy || !message.trim() || !status?.staged.length}>{busy ? "Running Git…" : `Commit${status?.staged.length ? ` ${status.staged.length} staged` : ""}`}</Button>
        {Object.values(workbench.documents).some(dirty) && <p className="text-xs text-muted-foreground">Unsaved editor drafts are not included. Stage reads files from disk.</p>}
      </form>
      {status?.truncated && <p className="wb-empty">Status is truncated. Group actions affect only the files shown.</p>}
      {!status && <p className="wb-empty">Loading changes…</p>}
      {GROUPS.map(group => {
        const entries = status?.[group.key] ?? []
        const staged = group.key === "staged"
        const paths = entries.map(entry => entry.path)
        return <section key={group.key} aria-label={group.label} className="border-b">
          <div className="flex min-h-11 items-center bg-muted/40 px-3"><h3 className="flex-1 text-xs font-medium">{group.label} <span className="ml-1 text-muted-foreground">{entries.length}</span></h3>
            <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label={`${staged ? "Unstage" : "Stage"} all ${group.label.toLowerCase()}`} disabled={busy || entries.length === 0} onClick={() => { void run(() => mutate(staged ? "unstage" : "stage", paths)) }}>{staged ? <MinusIcon /> : <PlusIcon />}</Button>
            {!staged && <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label={`Discard all ${group.label.toLowerCase()}`} disabled={busy || entries.length === 0} onClick={() => discard(paths)}><RotateCcwIcon /></Button>}
          </div>
          {entries.map(entry => <div className="flex min-h-11 items-center px-2 hover:bg-accent" key={entry.path}>
            <button className="flex min-h-11 min-w-0 flex-1 items-center gap-3 px-2 text-left text-xs" onClick={() => choose(entry.path, staged ? "staged" : "working")} onDoubleClick={() => choose(entry.path, staged ? "staged" : "working", true)} title={entry.path}><span className="font-mono" aria-label={`Git status ${entry.status}`}>{entry.status}</span><span className="truncate">{entry.path}</span></button>
            <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label={`${staged ? "Unstage" : "Stage"} ${entry.path}`} disabled={busy} onClick={() => { void run(() => mutate(staged ? "unstage" : "stage", [entry.path])) }}>{staged ? <MinusIcon /> : <PlusIcon />}</Button>
            {!staged && <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label={`Discard ${entry.path}`} disabled={busy} onClick={() => discard([entry.path])}><RotateCcwIcon /></Button>}
          </div>)}
          {entries.length === 0 && <p className="px-4 pb-3 text-xs text-muted-foreground">No files</p>}
        </section>
      })}
    </div>
    {output && <div className="max-h-48 shrink-0 overflow-auto border-t p-3"><div className="flex items-center justify-between text-xs"><span>{output.failed ? "Git command failed" : "Git output"}</span><button className="wb-action" onClick={() => setOutput(null)}>Dismiss</button></div><pre role={output.failed ? "alert" : "status"} className={`whitespace-pre-wrap break-all text-xs ${output.failed ? "text-destructive" : ""}`}>{output.text}</pre></div>}
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
  </div>
}
