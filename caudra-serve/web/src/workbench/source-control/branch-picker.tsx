import { useState, type ReactNode } from "react"
import { CheckIcon, CloudIcon, FolderIcon, GitBranchIcon, GitCommitHorizontalIcon, PlusIcon, TagIcon } from "lucide-react"

import { MAX_REVISION_SPEC } from "@/center/model"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { qualifiedRef, WORKING_TREE } from "@/workbench/compare"
import type { GitRefs } from "@/workbench/schema"

/** Switch to a branch, or create one, at `from` or else the current commit.
 * An empty name asks for one. */
export type BranchChoice = { kind: "create"; name: string; from?: string } | { kind: "switch"; name: string }

type Item = { key: string; label: string; icon: ReactNode; detail?: string; pick: () => void }

const ICON = "size-4 shrink-0"
const MUTED_ICON = `${ICON} text-muted-foreground`
export const HEAD = "HEAD"
export const CURRENT_COMMIT = "Current commit"

const matches = (name: string, typed: string) => name.toLowerCase().includes(typed.toLowerCase())

/** Local branches, then remote ones, then with `tags` the tags, whose names hold `typed`.
 * `pick` takes the ref's short name and its full one. */
function refItems(refs: GitRefs | null, typed: string, pick: (name: string, full: string) => void, tags: boolean): Item[] {
  const remotes = refs?.remotes.filter(branch => !branch.name.endsWith("/HEAD")) ?? []
  return [
    ...(refs?.branches ?? []).map(({ name: ref }) => ({ kind: "branch" as const, label: ref, icon: ref === refs?.current ? <CheckIcon className={ICON} /> : <GitBranchIcon className={MUTED_ICON} /> })),
    ...remotes.map(({ name: ref }) => ({ kind: "remote" as const, label: ref, icon: <CloudIcon className={MUTED_ICON} />, detail: "Remote branch" })),
    ...tags ? (refs?.tags ?? []).map(({ name: ref }) => ({ kind: "tag" as const, label: ref, icon: <TagIcon className={MUTED_ICON} />, detail: "Tag" })) : [],
  ].filter(item => matches(item.label, typed)).map(({ kind, ...item }) => ({ ...item, key: `${kind}:${item.label}`, pick: () => pick(item.label, qualifiedRef(kind, item.label)) }))
}

type PickerListProps = { label: string; placeholder: string; listLabel: string; loading: boolean; items: (typed: string) => Item[] }

/** A box that filters `items` by what is typed, over the list, which the arrows move through and Enter picks from. */
function PickerList({ label, placeholder, listLabel, loading, items }: PickerListProps) {
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  const listed = items(query.trim())
  return <>
    <Input autoFocus aria-label={label} placeholder={placeholder}
      value={query} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false}
      onChange={event => { setQuery(event.target.value); setSelection(0) }}
      onKeyDown={event => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setSelection(current => Math.max(0, Math.min(listed.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)))) }
        if (event.key === "Enter") { event.preventDefault(); listed[selection]?.pick() }
      }} />
    <div role="listbox" aria-label={listLabel} className="min-h-0 overflow-auto overscroll-contain">
      {loading && <p className="wb-empty">Loading branches…</p>}
      {listed.map((item, index) => <button key={item.key} role="option" aria-selected={index === selection}
        className="flex min-h-8 w-full items-center gap-2 rounded px-2 text-left text-sm aria-selected:bg-accent hover:bg-accent" onClick={item.pick} onMouseEnter={() => setSelection(index)}>
        {item.icon}
        <span className="truncate">{item.label}</span>
        {item.detail && <span className="ml-auto shrink-0 text-xs text-muted-foreground">{item.detail}</span>}
      </button>)}
    </div>
  </>
}

/** The picker as a dialog, or on a small screen as a sheet from the bottom. */
function PickerDialog({ title, description, close, children }: { title: string; description: string; close: () => void; children: ReactNode }) {
  const smallScreen = useSmallScreen()
  if (smallScreen) return <Sheet open onOpenChange={open => { if (!open) close() }}>
    <SheetContent side="bottom" className="workbench wb-picker-sheet h-[calc(0.8*var(--viewport-height,100dvh))]! gap-0 pb-[env(safe-area-inset-bottom)]">
      <SheetHeader><SheetTitle>{title}</SheetTitle><SheetDescription>{description}</SheetDescription></SheetHeader>
      <SheetBody className="flex flex-col gap-3 pb-4">{children}</SheetBody>
    </SheetContent>
  </Sheet>
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="workbench wb-picker flex max-h-[min(32rem,80dvh)] flex-col gap-3">
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
      </DialogHeader>
      {children}
    </DialogContent>
  </Dialog>
}

/** Local branches, then remote ones, filtered by what is typed. A name no
 * branch has offers to create it, at the current commit or at a branch,
 * remote branch or tag picked next. */
export function BranchPicker({ refs, close, choose }: { refs: GitRefs | null; close: () => void; choose: (choice: BranchChoice) => void }) {
  /** The name of the branch to create, while the picker lists where it can start. */
  const [creating, setCreating] = useState<string | null>(null)
  const done = (choice: BranchChoice) => { close(); choose(choice) }
  const switching = (typed: string): Item[] => {
    const name = refs?.branches.some(branch => branch.name === typed) ? "" : typed
    return [
      { key: "create", label: name ? `Create branch "${name}"` : "Create new branch…", icon: <PlusIcon className={ICON} />, pick: () => done({ kind: "create", name }) },
      { key: "create-from", label: name ? `Create branch "${name}" from…` : "Create new branch from…", icon: <PlusIcon className={ICON} />, pick: () => setCreating(name) },
      ...refItems(refs, typed, branch => done({ kind: "switch", name: branch }), false),
    ]
  }
  return <PickerDialog close={close} title={creating === null ? "Switch branch" : "Create branch from"}
    description={creating === null ? "Pick a branch to switch to, or type a name to create one." : `Pick the branch, remote branch or tag ${creating ? `"${creating}"` : "the new branch"} starts at.`}>
    {creating === null
      ? <PickerList key="switch" label="Branch name" placeholder="Select a branch or type a new name" listLabel="Branches" loading={!refs} items={switching} />
      : <PickerList key="create" label="Start point" placeholder="Select a branch or tag" listLabel="Start points" loading={!refs}
        items={typed => refItems(refs, typed, from => done({ kind: "create", name: creating, from }), true)} />}
  </PickerDialog>
}

type RevisionPickerProps = {
  title: string
  description: string
  refs: GitRefs | null
  /** Whether the working tree is a choice. */
  working: boolean
  close: () => void
  /** Takes the revision picked: a listed ref by its full name, typed text as
   * it stands, and undefined for the working tree. */
  choose: (revision: string | undefined) => void
}

/** The working tree, `HEAD`, branches, remote branches and tags, filtered by
 * what is typed. Text that names none of them is offered as it stands, for
 * the server to resolve. */
export function RevisionPicker({ title, description, refs, working, close, choose }: RevisionPickerProps) {
  const done = (revision: string | undefined) => { close(); choose(revision) }
  const items = (typed: string): Item[] => {
    const listed = refItems(refs, typed, (_, full) => done(full), true)
    const named = typed === "" || typed === HEAD || typed.length > MAX_REVISION_SPEC || listed.some(item => item.label === typed)
    return [
      ...named ? [] : [{ key: "typed", label: typed, icon: <GitCommitHorizontalIcon className={MUTED_ICON} />, detail: "Revision", pick: () => done(typed) }],
      ...working && matches(WORKING_TREE, typed) ? [{ key: "working", label: WORKING_TREE, icon: <FolderIcon className={MUTED_ICON} />, detail: "Files on disk", pick: () => done(undefined) }] : [],
      ...matches(HEAD, typed) ? [{ key: "head", label: HEAD, icon: <GitCommitHorizontalIcon className={MUTED_ICON} />, detail: CURRENT_COMMIT, pick: () => done(HEAD) }] : [],
      ...listed,
    ]
  }
  return <PickerDialog title={title} description={description} close={close}>
    <PickerList label="Revision" placeholder="Select a branch or tag, or type a commit" listLabel="Revisions" loading={!refs} items={items} />
  </PickerDialog>
}
