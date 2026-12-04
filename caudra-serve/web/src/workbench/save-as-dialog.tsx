import { useEffect, useId, useRef, useState, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { untitledTitle, worktreeKey, type CenterTab, type TabId, type WorktreeRef } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { PLACE_SEPARATOR, worktreeName, type Worktree } from "@/projects/api"
import { everyProject, hubName, nodeLabel, useApp } from "@/store"
import { CAUDRA_TITLES } from "./caudra-panel"
import { WorkbenchError, type FileRead } from "@/workbench/client"
import { extensionFor } from "./language"
import { browsable } from "@/workbench/model"
import { errorMessage } from "@/lib/error-message"
import { READ_ONLY_KIND, type CaudraKind } from "@/workbench/schema"
import { caudraMountsOf, keyOf, useWorkbenchClient, useWorktree, worktreeRefOf } from "./use-worktree"

export const SAVE_AS_TITLE = "Save as"
export const SAVE = "Save"
export const REPLACE = "Replace"
export const BINARY_TARGET = "That file is binary, so text cannot replace it. Pick another name."
const SELECT = "h-11 w-full min-w-0 rounded-md border bg-background px-3 text-base sm:text-sm"
const WORKTREE_PLACE = "worktree"
const NO_WORKTREES = "Add a project first, then save the file in it or one of its worktrees."
const UNTITLED_STEM = "untitled"
const EXISTS = 409

type Saving = { id: TabId; close?: boolean }
type Place = typeof WORKTREE_PLACE | CaudraKind
type Untitled = Extract<CenterTab, { kind: "untitled" }>
export type SaveClient = ReturnType<typeof useWorkbenchClient>

/** What {@link SaveToDialog} saves, and where it says so. */
export interface SaveTo {
  title: string
  description: string
  suggested: string
  /** Writes the file at `path`: a new one when `hash` is null, else over the file whose hash it is. */
  write: (client: SaveClient, path: string, hash: string | null) => Promise<unknown>
  /** Why the file read at a path cannot be replaced, if it cannot. */
  refuse?: (read: FileRead) => string | null
  saved: (target: Worktree, path: string) => void
  close: () => void
  /** What the button that writes says, Save unless given. */
  submitLabel?: string
  /** Whether a file already at the path may be replaced once the person confirms. Without it,
   * the dialog asks for another name. */
  replaces?: boolean
  /** The worktree picked at first, when listed, else the one the page shows. */
  initial?: WorktreeRef
  /** More choices, shown below the name, for the file at `path` in the worktree `client` writes to. */
  extra?: (client: SaveClient, path: string) => ReactNode
  /** Whether the choices in {@link extra} are complete, so the file at `path` can be written. */
  ready?: (path: string) => boolean
}

/** Why a new file cannot go where `path` names. */
export function takenNote(path: string): string {
  return `A file named ${path.split("/").at(-1)} is already there. Pick another name.`
}

/** Selects the name before its extension, so typing replaces the name and keeps the extension. */
function selectStem(input: HTMLInputElement) {
  const dot = input.value.lastIndexOf(".")
  input.setSelectionRange(0, dot > 0 ? dot : input.value.length)
}

function joined(...parts: string[]): string {
  return parts.map(part => part.replace(/^\/+|\/+$/g, "")).filter(Boolean).join("/")
}

/** Asks where to save the untitled file `saving` names, saves it there, and
 * shows the saved file in its tab, or closes the tab when `saving.close`. */
export default function SaveAsDialog({ saving }: { saving: Saving }) {
  const tab = useApp(state => state.center.tabs[saving.id])
  if (tab?.kind !== "untitled") return null
  return <SaveAs saving={saving} tab={tab} />
}

function SaveAs({ saving, tab }: { saving: Saving; tab: Untitled }) {
  const setSavingAs = useApp(state => state.setSavingAs)
  const replaceTab = useApp(state => state.replaceCenterTab)
  const dropTab = useApp(state => state.dropCenterTab)
  const drafts = useApp(state => state.untitled)
  const shown = useApp(state => state.shownLanguage[saving.id])
  const [suggested, setSuggested] = useState(`${UNTITLED_STEM}-${tab.number}`)

  useEffect(() => {
    let current = true
    void extensionFor(tab.language ?? shown).then(extension => { if (current) setSuggested(`${UNTITLED_STEM}-${tab.number}.${extension}`) })
    return () => { current = false }
  }, [tab.language, shown, tab.number])

  const text = () => drafts.text(tab.nonce)
  return <SaveToDialog
    title={SAVE_AS_TITLE}
    description={`Pick where ${untitledTitle(tab)} goes. Caudra makes any missing folders.`}
    suggested={suggested}
    write={(client, path, hash) => hash === null ? client.createFile(path, text()) : client.write(path, text(), hash)}
    refuse={read => read.status !== 304 && read.binary ? BINARY_TARGET : null}
    saved={(target, path) => {
      drafts.drop(tab.nonce)
      if (saving.close) dropTab(saving.id)
      else replaceTab(saving.id, { kind: "file", ...worktreeRefOf(target), path, ...(tab.language === undefined ? {} : { language: tab.language }) })
      setSavingAs(null)
    }}
    close={() => setSavingAs(null)}
  />
}

/** Asks which worktree, folder and name a file goes to, then writes it there. A file already
 * there is replaced only once the person confirms, and only as it was when they did. */
export function SaveToDialog({ title, description, suggested, write, refuse, saved, close, submitLabel = SAVE, replaces = true, initial, extra, ready }: SaveTo) {
  const setCaudraMounts = useApp(state => state.setCaudraMounts)
  const projects = useApp(useShallow(everyProject))
  const worktrees = projects.flatMap(browsable)
  const machines = useApp(useShallow(state => Object.fromEntries(projects.map(project => {
    const node = nodeOf(project)
    return [node, node === SELF_NODE ? hubName(state) : nodeLabel(state, node)]
  }))))
  const current = useWorktree()
  const [chosen, setChosen] = useState(() => {
    const asked = initial && worktreeKey(initial)
    if (asked && worktrees.some(tree => keyOf(tree) === asked)) return asked
    return current ? keyOf(current) : worktrees[0] ? keyOf(worktrees[0]) : null
  })
  const parent = worktrees.find(tree => keyOf(tree) === chosen) ?? null
  const mounts = useApp(useShallow(state => parent ? caudraMountsOf(state, parent).filter(mount => mount.kind !== READ_ONLY_KIND) : []))
  const [place, setPlace] = useState<Place>(WORKTREE_PLACE)
  const target = place === WORKTREE_PLACE ? parent : mounts.find(mount => mount.kind === place) ?? parent
  const client = useWorkbenchClient(target?.id ?? "", target ? nodeOf(target) : undefined, target?.instance)
  const parentClient = useWorkbenchClient(parent?.id ?? "", parent ? nodeOf(parent) : undefined, parent?.instance)
  const [folder, setFolder] = useState("")
  const [name, setName] = useState<string | null>(null)
  const named = useRef(false)
  const [folders, setFolders] = useState<string[]>([])
  const [replacing, setReplacing] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const listId = useId()
  const remote = Object.keys(machines).some(node => node !== SELF_NODE)

  useEffect(() => {
    if (!parent) return
    let current = true
    parentClient.caudraMounts().then(
      reply => { if (current) setCaudraMounts(worktreeRefOf(parent), reply.mounts) },
      () => undefined,
    )
    return () => { current = false }
  }, [parentClient])
  const listed = folder.includes("/") ? folder.slice(0, folder.lastIndexOf("/")) : ""
  useEffect(() => {
    if (!target) return
    let current = true
    client.tree(listed).then(
      reply => { if (current) setFolders(reply.entries.filter(entry => entry.kind === "directory").map(entry => `${entry.path}/`)) },
      () => { if (current) setFolders([]) },
    )
    return () => { current = false }
  }, [client, listed])

  const fileName = name ?? suggested
  const path = joined(folder, fileName)
  const perform = (run: () => Promise<void>) => {
    if (busy) return
    setBusy(true)
    setError(null)
    void run().catch((failure: unknown) => setError(errorMessage(failure))).finally(() => setBusy(false))
  }
  const create = () => perform(async () => {
    if (!target) return
    try {
      await write(client, path, null)
      saved(target, path)
    } catch (failure) {
      if (!(failure instanceof WorkbenchError) || failure.status !== EXISTS) throw failure
      if (!replaces) throw new Error(takenNote(path))
      setReplacing(path)
    }
  })
  const replace = (replaced: string) => perform(async () => {
    if (!target) return
    const read = await client.read(replaced)
    const refusal = refuse?.(read)
    if (refusal) throw new Error(refusal)
    await write(client, replaced, read.hash)
    saved(target, replaced)
  })

  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="workbench" showCloseButton={!busy} data-testid="save-as">
      {replacing !== null
        ? <DialogForm onSubmit={event => { event.preventDefault(); replace(replacing) }}>
          <DialogHeader>
            <DialogTitle>{`${REPLACE} ${replacing.split("/").at(-1)}?`}</DialogTitle>
            <DialogDescription className="break-words">{`${target?.root}/${replacing}`} already exists. Replacing it overwrites its contents.</DialogDescription>
          </DialogHeader>
          {error && <DialogBody><p role="alert" className="whitespace-pre-wrap break-words text-destructive">{error}</p></DialogBody>}
          <DialogFooter>
            <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={() => { setReplacing(null); setError(null) }}>Back</Button>
            <Button autoFocus className="min-h-11" variant="destructive" type="submit" disabled={busy}>{busy ? "Working…" : REPLACE}</Button>
          </DialogFooter>
        </DialogForm>
        : <DialogForm onSubmit={event => { event.preventDefault(); create() }}>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>{description}</DialogDescription>
          </DialogHeader>
          <DialogBody className="space-y-4">
            {worktrees.length === 0
              ? <p className="text-sm text-muted-foreground">{NO_WORKTREES}</p>
              : <fieldset disabled={busy} className="grid min-w-0 gap-4">
                <label className="grid min-w-0 gap-1.5 text-sm">
                  Worktree
                  <select aria-label="Worktree" className={SELECT} value={chosen ?? ""} onChange={event => { setChosen(event.target.value); setPlace(WORKTREE_PLACE); setFolder("") }}>
                    {projects.map(project => <optgroup key={`${nodeOf(project)}/${project.instance ?? ""}/${project.id}`} label={remote ? `${machines[nodeOf(project)]}${PLACE_SEPARATOR}${project.name}` : project.name}>
                      {browsable(project).map(tree => <option key={keyOf(tree)} value={keyOf(tree)}>{worktreeName(tree)}</option>)}
                    </optgroup>)}
                  </select>
                </label>
                <label className="grid min-w-0 gap-1.5 text-sm">
                  Save in
                  <select aria-label="Save in" className={SELECT} value={place} onChange={event => { setPlace(event.target.value as Place); setFolder("") }}>
                    <option value={WORKTREE_PLACE}>The worktree</option>
                    {mounts.map(mount => <option key={mount.kind} value={mount.kind}>{CAUDRA_TITLES[mount.kind]}</option>)}
                  </select>
                </label>
                <Input aria-label="Folder path" placeholder="Folder, blank for the top level" list={listId} value={folder} onChange={event => setFolder(event.target.value)} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} />
                <datalist id={listId}>{folders.map(entry => <option key={entry} value={entry} />)}</datalist>
                <label className="grid min-w-0 gap-1.5 text-sm">
                  Name
                  <Input autoFocus aria-label="File name" value={fileName} onChange={event => setName(event.target.value)} onFocus={event => {
                    if (named.current) return
                    named.current = true
                    selectStem(event.currentTarget)
                  }} required autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} />
                </label>
                {target && <p className="break-all text-xs text-muted-foreground" data-testid="save-as-path">{`${target.root}/${path}`}</p>}
                {target && extra?.(client, path)}
              </fieldset>}
            {error && <p role="alert" className="whitespace-pre-wrap break-words text-destructive">{error}</p>}
          </DialogBody>
          <DialogFooter>
            <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={close}>Cancel</Button>
            <Button className="min-h-11" type="submit" disabled={busy || !target || ready?.(path) === false || fileName.trim() === ""}>{busy ? "Working…" : submitLabel}</Button>
          </DialogFooter>
        </DialogForm>}
    </DialogContent>
  </Dialog>
}
