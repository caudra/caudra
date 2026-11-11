import { useContext } from "react"

import { closeBrowserPage } from "@/browser/discovery"
import { closeTargets, worktreeKey, type CenterLayout, type CenterTab, type CloseScope, type TabId } from "@/center/model"
import { StoreContext, useApp } from "@/store"
import { WorkbenchDialog } from "@/workbench/dialogs"
import { hostedWorkbench } from "@/workbench/editors"
import { dirty, type Document } from "@/workbench/model"

export const CLOSE_WITHOUT_SAVING = "Close without saving?"
export const CLOSE_WITHOUT_SAVING_ACTION = "Close without saving"
export const CLOSE_TABS_ACTION = "Close tabs"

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
      case "chat":
        return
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
 * terminal among several tabs. The chat and a file still saving stay. */
export function useCloseTabs(): (ids: TabId[]) => void {
  const store = useContext(StoreContext)!
  const closeNow = useCloseNow()
  return (ids) => {
    const { center, setClosingTabs } = store.getState()
    const targets = ids.flatMap((id) => {
      const tab = center.tabs[id]
      return tab === undefined || tab.kind === "chat" || closeWaits(tab) ? [] : [{ id, tab }]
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
  const setClosingTabs = useApp((state) => state.setClosingTabs)
  const closeNow = useCloseNow()
  if (ids === null) return null
  const open = ids.flatMap((id) => (tabs[id] === undefined ? [] : [{ id, tab: tabs[id] }]))
  const paths = open.flatMap(({ tab }) => ((tab.kind === "file" || tab.kind === "merge") && unsaved(tab) ? [tab.path] : []))
  const terminals = open.filter(({ tab }) => tab.kind === "terminal").length
  const one = open.length === 1
  const description = [
    paths.length > 0 && `Unsaved edits to ${paths.join(", ")} will be lost.`,
    terminals > 0 && `${plural(terminals, "terminal")} and the programs in ${terminals === 1 ? "it" : "them"} will end.`,
  ].filter((sentence) => sentence !== false)
  return (
    <WorkbenchDialog
      action={{
        title: one ? CLOSE_WITHOUT_SAVING : `Close ${plural(open.length, "tab")}?`,
        description: description.join(" "),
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
