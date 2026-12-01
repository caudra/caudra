import { useContext, type ReactNode } from "react"
import { FilePlusIcon, GlobeIcon, MessageSquarePlusIcon, SquareTerminalIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { sessionBrowserProject, useSessionBrowserProject } from "#web/browser/discovery"
import type { GroupId, WorktreeRef } from "@/center/model"
import { NEW_CHAT, newChatTab } from "#web/center/tab-menu"
import { FileTypeIcon } from "#web/components/file-icon"
import { nodeOf, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { useKept } from "@/lib/use-kept"
import { newTerminalDirectory, newTerminalNode } from "#web/lib/session-directory"
import { checkouts } from "@/projects/api"
import { usePanel } from "#web/router"
import { everyProject, machineLabel, newTerminalRefusal, StoreContext, useApp } from "@/store"
import { NEW_FILE_KINDS, NEW_FILE_TYPES, newFileName, type NewFileKind } from "@/workbench/new-file"

export const NEW_FILE = "New file"
export const TEXT_DRAFT = "Text draft"
export const OPEN_SECTION = "Open"
export const NEW_TERMINAL = "New terminal"
export const NEW_BROWSER_TAB = "New browser tab"
export const NEW_TERMINAL_IN = "New terminal in…"
export const NEW_BROWSER_TAB_IN = "New browser tab in…"
export const ADDS_PROJECT = "Adds this directory as a project first."
const TERMINAL = "Terminal"
const BROWSER_TAB = "Browser tab"

const NEW_FILE_IDS = { markdown: "new-markdown", sheet: "new-sheet", drawing: "new-drawing", document: "new-document" } as const satisfies Record<NewFileKind, string>

/** A place a new tab can open in, named with its machine. */
export interface OpenPlace {
  key: string
  label: string
  node: NodeId
  open: () => void
}

/** What a New menu offers: a tab it opens at once, or `places` to pick from
 * first, each greyed out with the reason its machine refuses when `refuses`. */
export interface NewTabItem {
  id: "new-chat" | "new-file" | "new-terminal" | "new-browser-tab" | (typeof NEW_FILE_IDS)[NewFileKind]
  label: string
  /** The shorter name Home's buttons show. */
  short: string
  icon: ReactNode
  disabled: boolean
  /** Why it is disabled, or what choosing it does first. */
  note: string | null
  run?: () => void
  places?: OpenPlace[]
  refuses?: boolean
}

/** A run of New menu items, under `label` when it has one. */
export interface NewTabSection {
  id: string
  label?: string
  items: NewTabItem[]
}

/** What opens a new terminal or browser tab, and what makes each kind of new file. */
export interface CreateCommands {
  open: NewTabItem[]
  files: NewTabItem[]
}

/** The names of the linked machines among `nodes`, and what refuses a terminal on each. */
export function useMachineNotes(nodes: NodeId[]) {
  const names = useApp(useShallow((state) => Object.fromEntries(nodes.map((node) => [node, machineLabel(state, node)]))))
  const refusals = useApp(useShallow((state) => Object.fromEntries(nodes.map((node) => [node, newTerminalRefusal(state, node)]))))
  return { names, refusals }
}

/** What the `+` menu, the New picker and Home make in pane `group`. `opened` runs first whenever
 * one opens a tab or the New file dialog, which suggests `worktree` when given. */
export function useCreateCommands(group: GroupId, opened: () => void = () => undefined, worktree?: WorktreeRef): CreateCommands {
  const directory = useApp(newTerminalDirectory)
  const terminalNode = useApp(newTerminalNode)
  const refusal = useApp((state) => newTerminalRefusal(state, terminalNode))
  const openTerminal = useApp((state) => state.openTerminal)
  const openTab = useApp((state) => state.openCenterTab)
  const openUntitled = useApp((state) => state.openUntitled)
  const setCreatingFile = useApp((state) => state.setCreatingFile)
  const addProject = useApp((state) => state.addProject)
  const online = useApp((state) => state.connection === "online")
  const checkoutPlaces = useApp(useKept((state) => checkouts(everyProject(state)).map(({ label, group }) => ({ label, group }))))
  const projectPlaces = useApp(useKept((state) => everyProject(state).map(({ id, name, node, instance }) => ({ id, name, node, instance }))))
  const store = useContext(StoreContext)!
  const { sessionId } = usePanel()
  const { node, cwd, project } = useSessionBrowserProject()
  const openBrowser = async () => {
    let target = project
    if (target === null && cwd !== null && (await addProject(cwd, node))) {
      target = sessionBrowserProject(store.getState(), sessionId).project
    }
    if (target !== null) openTab({ kind: "browser-new", node, project: target, nonce: randomId() }, { group, focus: true })
  }
  const typed = NEW_FILE_KINDS.map((kind): NewTabItem => ({
    id: NEW_FILE_IDS[kind],
    label: NEW_FILE_TYPES[kind].menuLabel,
    short: NEW_FILE_TYPES[kind].shortLabel,
    icon: <FileTypeIcon path={newFileName(kind)} />,
    disabled: false,
    note: null,
    run: () => {
      opened()
      setCreatingFile({ kind, group, ...(worktree === undefined ? {} : { worktree }) })
    },
  }))
  const draft: NewTabItem = {
    id: "new-file",
    label: TEXT_DRAFT,
    short: TEXT_DRAFT,
    icon: <FilePlusIcon />,
    disabled: false,
    note: null,
    run: () => {
      opened()
      openUntitled(group)
    },
  }
  const terminal: NewTabItem =
    directory === null
      ? {
          id: "new-terminal",
          label: NEW_TERMINAL_IN,
          short: TERMINAL,
          icon: <SquareTerminalIcon />,
          disabled: !online,
          note: null,
          refuses: true,
          places: checkoutPlaces.map(({ label, group: checkout }) => ({
            key: `${checkout.instance ?? ""}${checkout.sessions}`,
            label,
            node: nodeOf(checkout),
            open: () => {
              opened()
              void openTerminal(checkout.root, undefined, nodeOf(checkout))
            },
          })),
        }
      : {
          id: "new-terminal",
          label: NEW_TERMINAL,
          short: TERMINAL,
          icon: <SquareTerminalIcon />,
          disabled: !online || refusal !== null,
          note: online ? refusal : null,
          run: () => {
            opened()
            void openTerminal(directory, undefined, terminalNode)
          },
        }
  const browser: NewTabItem =
    project === null && cwd === null
      ? {
          id: "new-browser-tab",
          label: NEW_BROWSER_TAB_IN,
          short: BROWSER_TAB,
          icon: <GlobeIcon />,
          disabled: !online,
          note: null,
          refuses: false,
          places: projectPlaces.map((listed) => ({
            key: `${nodeOf(listed)}/${listed.instance ?? ""}/${listed.id}`,
            label: listed.name,
            node: nodeOf(listed),
            open: () => {
              opened()
              openTab({ kind: "browser-new", node: nodeOf(listed), project: listed.id, nonce: randomId() }, { group, focus: true })
            },
          })),
        }
      : {
          id: "new-browser-tab",
          label: NEW_BROWSER_TAB,
          short: BROWSER_TAB,
          icon: <GlobeIcon />,
          disabled: !online,
          note: online && project === null ? ADDS_PROJECT : null,
          run: () => {
            opened()
            void openBrowser()
          },
        }
  return { open: [terminal, browser], files: [...typed, draft] }
}

/** What the `+` menu and the New picker offer for pane `group`, in sections. `opened`
 * runs first whenever an item opens a tab. */
export function useNewTabItems(group: GroupId, opened: () => void = () => undefined): NewTabSection[] {
  const online = useApp((state) => state.connection === "online")
  const store = useContext(StoreContext)!
  const openTab = useApp((state) => state.openCenterTab)
  const { open, files } = useCreateCommands(group, opened)
  const chat: NewTabItem = {
    id: "new-chat",
    label: NEW_CHAT,
    short: NEW_CHAT,
    icon: <MessageSquarePlusIcon />,
    disabled: !online,
    note: null,
    run: () => {
      opened()
      openTab(newChatTab(store.getState()), { group, focus: true })
    },
  }
  return [
    { id: "session", items: [chat] },
    { id: "open", label: OPEN_SECTION, items: open },
    { id: "files", label: NEW_FILE, items: files },
  ]
}
