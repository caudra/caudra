import { Fragment, useContext, useState } from "react"

import { closeBrowserPage } from "#web/browser/discovery"
import { activeTab, closeTargets, untitledTitle, worktreeKey, type CenterLayout, type CenterTab, type CloseScope, type TabId } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { nodeOf, type NodeId } from "@/lib/node"
import { JumpLink } from "#web/projects/jump"
import { StoreContext, useApp } from "@/store"
import { terminalLabel } from "@/terminal/api"
import { WorkbenchDialog } from "#web/workbench/dialogs"
import { hostedWorkbench } from "#web/workbench/editors"
import { dirty, type Document } from "@/workbench/model"
import type { UntitledDrafts } from "@/workbench/untitled"

export const CLOSE_TABS_ACTION = "Close tabs"
export const SAVE = "Save"
export const DONT_SAVE = "Don't save"
export const CHANGES_LOST = "Your changes are lost if you don't save them."
const TERMINAL = "Terminal"

function fileDocument(tab: CenterTab): Document | undefined {
  if (tab.kind !== "file" && tab.kind !== "merge") return undefined
  const documents = hostedWorkbench(worktreeKey(tab))?.workbench.documents
  return documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
}

/** Whether `tab` holds a file with edits it has not saved, or an untitled file with text. */
export function unsaved(tab: CenterTab, untitled: UntitledDrafts): boolean {
  if (tab.kind === "untitled") return untitled.text(tab.nonce) !== ""
  const document = fileDocument(tab)
  return document !== undefined && dirty(document)
}

/** Whether closing `tab` waits, as a file does while it saves. */
export function closeWaits(tab: CenterTab): boolean {
  return fileDocument(tab)?.saving ?? false
}

/** The tabs a bulk close from `id` closes: `saved` leaves files with unsaved edits. */
export function bulkTargets({ center, untitled }: { center: CenterLayout; untitled: UntitledDrafts }, id: TabId, scope: CloseScope): TabId[] {
  return closeTargets(center, id, scope, (target) => center.tabs[target] !== undefined && unsaved(center.tabs[target], untitled))
}

export function plural(count: number, noun: string): string {
  return count === 1 ? `1 ${noun}` : `${count} ${noun}s`
}

function focusShownTab(center: CenterLayout) {
  const selector = `[data-tab-id="${CSS.escape(activeTab(center))}"] [role="tab"]`
  requestAnimationFrame(() => document.querySelector<HTMLElement>(selector)?.focus())
}

function useCloseNow(): (id: TabId, tab: CenterTab) => void {
  const store = useContext(StoreContext)!
  const closeTerminal = useApp((state) => state.closeTerminal)
  const drop = useApp((state) => state.dropCenterTab)
  const untitled = useApp((state) => state.untitled)
  const incognito = useApp((state) => state.incognito)
  return (id, tab) => {
    switch (tab.kind) {
      case "terminal":
        void closeTerminal(tab.id, tab.node)
        return
      case "incognito":
        incognito.close(tab.id)
        drop(id)
        focusShownTab(store.getState().center)
        return
      case "browser":
        closeBrowserPage(tab.project, tab.node, tab.page)
        break
      case "file":
      case "merge":
        if (unsaved(tab, untitled)) hostedWorkbench(worktreeKey(tab))?.workbench.close(tab.path)
        break
    }
    drop(id)
  }
}

/** Closes tabs, but asks first when that loses unsaved edits, or ends a
 * terminal among several tabs. A file still saving stays, and a chat's
 * session goes on without its tab. */
export function useCloseTabs(): (ids: TabId[]) => void {
  const store = useContext(StoreContext)!
  const closeNow = useCloseNow()
  return (ids) => {
    const { center, untitled, setClosingTabs } = store.getState()
    const targets = ids.flatMap((id) => {
      const tab = center.tabs[id]
      return tab === undefined || closeWaits(tab) ? [] : [{ id, tab }]
    })
    const asks = targets.some(({ tab }) => unsaved(tab, untitled) || (targets.length > 1 && (tab.kind === "terminal" || tab.kind === "incognito")))
    if (asks) setClosingTabs(targets.map(({ id }) => id))
    else for (const { id, tab } of targets) closeNow(id, tab)
  }
}

/** Asks before closing the tabs that wait on the user. */
export function CloseTabsDialog() {
  const ids = useApp((state) => state.closingTabs)
  const tabs = useApp((state) => state.center.tabs)
  const untitled = useApp((state) => state.untitled)
  const listedTerminals = useApp((state) => state.terminals)
  const setClosingTabs = useApp((state) => state.setClosingTabs)
  const closeNow = useCloseNow()
  if (ids === null) return null
  const open = ids.flatMap((id) => (tabs[id] === undefined ? [] : [{ id, tab: tabs[id] }]))
  if (open.length === 1 && unsaved(open[0]!.tab, untitled)) return <SaveChangesDialog key={open[0]!.id} id={open[0]!.id} tab={open[0]!.tab} />
  const privateChats = open.filter(({ tab }) => tab.kind === "incognito").length
  const files = open.flatMap(({ id, tab }) => ((tab.kind === "file" || tab.kind === "merge") && unsaved(tab, untitled) ? [{ id, tab, name: tab.path }] : []))
  const drafts = open.flatMap(({ tab }) => (tab.kind === "untitled" && unsaved(tab, untitled) ? [untitledTitle(tab)] : []))
  const terminals = open.flatMap(({ id, tab }) => {
    if (tab.kind !== "terminal") return []
    const listed = listedTerminals.find((terminal) => terminal.id === tab.id && nodeOf(terminal) === tab.node)
    return [{ id, tab, name: listed === undefined ? TERMINAL : terminalLabel(listed) }]
  })
  const links = (named: { id: TabId; tab: CenterTab & { node: NodeId }; name: string }[]) =>
    named.map(({ id, tab, name }, index) => (
      <Fragment key={id}>
        {index > 0 && ", "}
        <JumpLink jump={{ kind: "tab", tab }} onJump={() => setClosingTabs(null)}>
          {name}
        </JumpLink>
      </Fragment>
    ))
  const edited = files.length + drafts.length > 0
  const description = (
    <>
      {edited && (
        <>
          Unsaved edits to {links(files)}
          {files.length > 0 && drafts.length > 0 && ", "}
          {drafts.join(", ")} will be lost.
        </>
      )}
      {edited && terminals.length > 0 && " "}
      {terminals.length > 0 && (
        <>
          {plural(terminals.length, "terminal")} ({links(terminals)}) and the programs in {terminals.length === 1 ? "it" : "them"} will end.
        </>
      )}
      {privateChats > 0 && ` Closing will discard ${plural(privateChats, "incognito chat")}.`}
    </>
  )
  return (
    <WorkbenchDialog
      action={{
        title: `Close ${plural(open.length, "tab")}?`,
        description,
        action: CLOSE_TABS_ACTION,
        destructive: true,
        run: async () => {
          for (const { id, tab } of open) closeNow(id, tab)
        },
      }}
      close={() => setClosingTabs(null)}
    />
  )
}

/** Asks whether to save the one file a close would lose edits to. Saving an
 * untitled file asks where first, and a file that fails to save stays open
 * on its error. */
function SaveChangesDialog({ id, tab }: { id: TabId; tab: CenterTab }) {
  const setClosingTabs = useApp((state) => state.setClosingTabs)
  const setSavingAs = useApp((state) => state.setSavingAs)
  const focus = useApp((state) => state.focusCenterTab)
  const closeNow = useCloseNow()
  const [busy, setBusy] = useState(false)
  const name = tab.kind === "untitled" ? untitledTitle(tab) : tab.kind === "file" || tab.kind === "merge" ? tab.path : ""
  const dismiss = () => setClosingTabs(null)
  const save = async () => {
    if (tab.kind === "untitled") {
      dismiss()
      setSavingAs({ id, close: true })
      return
    }
    if (tab.kind !== "file" && tab.kind !== "merge") return
    setBusy(true)
    const saved = await hostedWorkbench(worktreeKey(tab))?.workbench.save(tab.path)
    setBusy(false)
    dismiss()
    if (saved) closeNow(id, tab)
    else focus(id)
  }
  return (
    <Dialog open onOpenChange={(open) => !open && !busy && dismiss()}>
      <DialogContent className="workbench" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle className="break-words">{`Save changes to ${name}?`}</DialogTitle>
          <DialogDescription>{CHANGES_LOST}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={dismiss}>
            Cancel
          </Button>
          <Button
            className="min-h-11"
            variant="destructive"
            type="button"
            disabled={busy}
            onClick={() => {
              dismiss()
              closeNow(id, tab)
            }}
          >
            {DONT_SAVE}
          </Button>
          <Button autoFocus className="min-h-11" type="button" disabled={busy} onClick={() => void save()}>
            {busy ? "Saving…" : SAVE}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
