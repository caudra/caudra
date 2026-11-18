import { useEffect, useId, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { untitledTitle, type CenterTab, type TabId } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { THIS_MACHINE } from "#web/nodes/nodes-panel"
import { PLACE_SEPARATOR, worktreeName, type Project } from "@/projects/api"
import { everyProject, nodeLabel, useApp, type AppState } from "@/store"
import { CAUDRA_TITLES } from "./caudra-panel"
import { WorkbenchError } from "@/workbench/client"
import { extensionFor } from "./language"
import { errorMessage } from "@/lib/error-message"
import type { CaudraKind } from "@/workbench/schema"
import { caudraMountsOf, keyOf, useWorkbenchClient, useWorktree, worktreeRefOf } from "./use-worktree"

export const SAVE_AS_TITLE = "Save as"
export const SAVE = "Save"
export const REPLACE = "Replace"
export const BINARY_TARGET = "That file is binary, so text cannot replace it. Pick another name."
const SELECT = "h-11 w-full min-w-0 rounded-md border bg-background px-3 text-base sm:text-sm"
const WORKTREE_PLACE = "worktree"
const NO_WORKTREES = "Add a git project first, then save the file in one of its worktrees."
const UNTITLED_STEM = "untitled"

type Saving = { id: TabId; close?: boolean }
type Place = typeof WORKTREE_PLACE | CaudraKind
type Untitled = Extract<CenterTab, { kind: "untitled" }>

/** Every listed project with worktrees, the server's own first. */
function gitProjects(state: AppState): Project[] {
  return everyProject(state).filter(project => (project.worktrees ?? []).length > 0)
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
  const setCaudraMounts = useApp(state => state.setCaudraMounts)
  const drafts = useApp(state => state.untitled)
  const shown = useApp(state => state.shownLanguage[saving.id])
  const projects = useApp(useShallow(gitProjects))
  const worktrees = projects.flatMap(project => project.worktrees ?? [])
  const machines = useApp(useShallow(state => Object.fromEntries(projects.map(project => {
    const node = nodeOf(project)
    return [node, node === SELF_NODE ? THIS_MACHINE : nodeLabel(state, node)]
  }))))
  const current = useWorktree()
  const [chosen, setChosen] = useState(() => current ? keyOf(current) : worktrees[0] ? keyOf(worktrees[0]) : null)
  const parent = worktrees.find(tree => keyOf(tree) === chosen) ?? null
  const mounts = useApp(useShallow(state => parent ? caudraMountsOf(state, parent) : []))
  const [place, setPlace] = useState<Place>(WORKTREE_PLACE)
  const target = place === WORKTREE_PLACE ? parent : mounts.find(mount => mount.kind === place) ?? parent
  const client = useWorkbenchClient(target?.id ?? "", target ? nodeOf(target) : undefined, target?.instance)
  const parentClient = useWorkbenchClient(parent?.id ?? "", parent ? nodeOf(parent) : undefined, parent?.instance)
  const [folder, setFolder] = useState("")
  const [name, setName] = useState<string | null>(null)
  const [suggested, setSuggested] = useState(`${UNTITLED_STEM}-${tab.number}`)
  const [folders, setFolders] = useState<string[]>([])
  const [replacing, setReplacing] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const listId = useId()
  const remote = Object.keys(machines).some(node => node !== SELF_NODE)

  useEffect(() => {
    let current = true
    void extensionFor(tab.language ?? shown).then(extension => { if (current) setSuggested(`${UNTITLED_STEM}-${tab.number}.${extension}`) })
    return () => { current = false }
  }, [tab.language, shown, tab.number])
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
    client.tree(listed, true).then(
      reply => { if (current) setFolders(reply.entries.filter(entry => entry.kind === "directory").map(entry => `${entry.path}/`)) },
      () => { if (current) setFolders([]) },
    )
    return () => { current = false }
  }, [client, listed])

  const fileName = name ?? suggested
  const path = joined(folder, fileName)
  const close = () => setSavingAs(null)
  const saved = () => {
    if (!target) return
    drafts.drop(tab.nonce)
    if (saving.close) dropTab(saving.id)
    else replaceTab(saving.id, { kind: "file", ...worktreeRefOf(target), path, ...(tab.language === undefined ? {} : { language: tab.language }) })
    close()
  }
  const perform = (run: () => Promise<void>) => {
    if (busy) return
    setBusy(true)
    setError(null)
    void run().catch((failure: unknown) => setError(errorMessage(failure))).finally(() => setBusy(false))
  }
  const create = () => perform(async () => {
    try {
      await client.createFile(path, drafts.text(tab.nonce))
      saved()
    } catch (failure) {
      if (!(failure instanceof WorkbenchError) || failure.status !== 409) throw failure
      setReplacing(path)
    }
  })
  const replace = (replaced: string) => perform(async () => {
    const read = await client.read(replaced, { include_ignored: true })
    if (read.status !== 304 && read.binary) throw new Error(BINARY_TARGET)
    await client.write(replaced, drafts.text(tab.nonce), read.hash, true)
    saved()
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
            <DialogTitle>{SAVE_AS_TITLE}</DialogTitle>
            <DialogDescription>Pick where {untitledTitle(tab)} goes. Caudra makes any missing folders.</DialogDescription>
          </DialogHeader>
          <DialogBody className="space-y-4">
            {worktrees.length === 0
              ? <p className="text-sm text-muted-foreground">{NO_WORKTREES}</p>
              : <fieldset disabled={busy} className="grid min-w-0 gap-4">
                <label className="grid min-w-0 gap-1.5 text-sm">
                  Worktree
                  <select aria-label="Worktree" className={SELECT} value={chosen ?? ""} onChange={event => { setChosen(event.target.value); setPlace(WORKTREE_PLACE); setFolder("") }}>
                    {projects.map(project => <optgroup key={`${nodeOf(project)}/${project.instance ?? ""}/${project.id}`} label={remote ? `${machines[nodeOf(project)]}${PLACE_SEPARATOR}${project.name}` : project.name}>
                      {(project.worktrees ?? []).map(tree => <option key={keyOf(tree)} value={keyOf(tree)}>{worktreeName(tree)}</option>)}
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
                  <Input autoFocus aria-label="File name" value={fileName} onChange={event => setName(event.target.value)} required autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} />
                </label>
                {target && <p className="break-all text-xs text-muted-foreground" data-testid="save-as-path">{`${target.root}/${path}`}</p>}
              </fieldset>}
            {error && <p role="alert" className="whitespace-pre-wrap break-words text-destructive">{error}</p>}
          </DialogBody>
          <DialogFooter>
            <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={close}>Cancel</Button>
            <Button className="min-h-11" type="submit" disabled={busy || !target || fileName.trim() === ""}>{busy ? "Working…" : SAVE}</Button>
          </DialogFooter>
        </DialogForm>}
    </DialogContent>
  </Dialog>
}
