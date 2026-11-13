import { Fragment, useContext } from "react"

import { closeBrowserPage } from "@/browser/discovery"
import { closeTargets, worktreeKey, type CenterLayout, type CenterTab, type CloseScope, type TabId } from "@/center/model"
import { nodeOf, type NodeId } from "@/lib/node"
import { JumpLink } from "@/projects/jump"
import { StoreContext, useApp } from "@/store"
import { terminalLabel } from "@/terminal/api"
import { WorkbenchDialog } from "@/workbench/dialogs"
import { hostedWorkbench } from "@/workbench/editors"
import { dirty, type Document } from "@/workbench/model"

export const CLOSE_WITHOUT_SAVING = "Close without saving?"
export const CLOSE_WITHOUT_SAVING_ACTION = "Close without saving"
export const CLOSE_TABS_ACTION = "Close tabs"
const TERMINAL = "Terminal"

function fileDocument(tab: CenterTab): Document | undefined {
  if (tab.kind !== "file" && tab.kind !== "merge") return undefined
  const documents = hostedWorkbench(worktreeKey(tab))?.workbench.documents
  return documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
}

/** Whether `tab` holds a file with edits it has not saved. */
export function unsaved(tab: CenterTab): boolean {
  const document = fileDocument(tab)
  return document !== undefined && dirty(document)
}

/** Whether closing `tab` waits, as a file does while it saves. */
export function closeWaits(tab: CenterTab): boolean {
  return fileDocument(tab)?.saving ?? false
}

/** The tabs a bulk close from `id` closes: `saved` leaves files with unsaved edits. */
export function bulkTargets(layout: CenterLayout, id: TabId, scope: CloseScope): TabId[] {
  return closeTargets(layout, id, scope, (target) => layout.tabs[target] !== undefined && unsaved(layout.tabs[target]))
}

export function plural(count: number, noun: string): string {
  return count === 1 ? `1 ${noun}` : `${count} ${noun}s`
}

function useCloseNow(): (id: TabId, tab: CenterTab) => void {
  const closeTerminal = useApp((state) => state.closeTerminal)
  const drop = useApp((state) => state.dropCenterTab)
  return (id, tab) => {
    switch (tab.kind) {
      case "terminal":
        void closeTerminal(tab.id, tab.node)
        return
      case "browser":
        closeBrowserPage(tab.project, tab.node, tab.page)
        break
      case "file":
      case "merge":
        if (unsaved(tab)) hostedWorkbench(worktreeKey(tab))?.workbench.close(tab.path)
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
    const { center, setClosingTabs } = store.getState()
    const targets = ids.flatMap((id) => {
      const tab = center.tabs[id]
      return tab === undefined || closeWaits(tab) ? [] : [{ id, tab }]
    })
    const asks = targets.some(({ tab }) => unsaved(tab) || (targets.length > 1 && tab.kind === "terminal"))
    if (asks) setClosingTabs(targets.map(({ id }) => id))
    else for (const { id, tab } of targets) closeNow(id, tab)
  }
}

/** Asks before closing the tabs that wait on the user. */
export function CloseTabsDialog() {
  const ids = useApp((state) => state.closingTabs)
  const tabs = useApp((state) => state.center.tabs)
  const listedTerminals = useApp((state) => state.terminals)
  const setClosingTabs = useApp((state) => state.setClosingTabs)
  const closeNow = useCloseNow()
  if (ids === null) return null
  const open = ids.flatMap((id) => (tabs[id] === undefined ? [] : [{ id, tab: tabs[id] }]))
  const files = open.flatMap(({ id, tab }) => ((tab.kind === "file" || tab.kind === "merge") && unsaved(tab) ? [{ id, tab, name: tab.path }] : []))
  const terminals = open.flatMap(({ id, tab }) => {
    if (tab.kind !== "terminal") return []
    const listed = listedTerminals.find((terminal) => terminal.id === tab.id && nodeOf(terminal) === tab.node)
    return [{ id, tab, name: listed === undefined ? TERMINAL : terminalLabel(listed) }]
  })
  const one = open.length === 1
  const links = (named: { id: TabId; tab: CenterTab & { node: NodeId }; name: string }[]) =>
    named.map(({ id, tab, name }, index) => (
      <Fragment key={id}>
        {index > 0 && ", "}
        <JumpLink jump={{ kind: "tab", tab }} onJump={() => setClosingTabs(null)}>
          {name}
        </JumpLink>
      </Fragment>
    ))
  const description = (
    <>
      {files.length > 0 && <>Unsaved edits to {links(files)} will be lost.</>}
      {files.length > 0 && terminals.length > 0 && " "}
      {terminals.length > 0 && (
        <>
          {plural(terminals.length, "terminal")} ({links(terminals)}) and the programs in {terminals.length === 1 ? "it" : "them"} will end.
        </>
      )}
    </>
  )
  return (
    <WorkbenchDialog
      action={{
        title: one ? CLOSE_WITHOUT_SAVING : `Close ${plural(open.length, "tab")}?`,
        description,
        action: one ? CLOSE_WITHOUT_SAVING_ACTION : CLOSE_TABS_ACTION,
        destructive: true,
        run: async () => {
          for (const { id, tab } of open) closeNow(id, tab)
        },
      }}
      close={() => setClosingTabs(null)}
    />
  )
}
