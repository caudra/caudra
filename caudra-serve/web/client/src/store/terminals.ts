import type { StateCreator } from "zustand/vanilla"

import type { ServerAddress } from "@/acp/socket"
import { chatTabId, groupOf, tabId, type CenterTab, type GroupId } from "@/center/model"
import type { ChatSession } from "@/chat/types"
import { actionLogEnabled } from "@/lib/action-log"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { isRevoked, linkedMachines, machineReachable, remoteMachines, servesTerminals, type AppState } from "@/store"
import { isComputerRefusal } from "@/store/computers"
import { scopeHolds } from "@/store/projects"
import type { Fetch, TokenStorage } from "@/store/shell"
import { terminalsApi, type TerminalInfo, type TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import { refusedText, type OpenNotice, type OpenTarget } from "@/terminal/open"
import {
  openTerminalSocket,
  SYNC_MODE,
  TerminalGone,
  TerminalLink,
  terminalSocketUrl,
  type Screen,
  type SocketEvents,
  type TerminalSocket,
} from "@/terminal/link"
import { DEFAULT_MODE, MODE_SETTINGS, type ModeSetting } from "@/terminal/adapt"
import { exposeTerminalMetrics, TerminalMetrics } from "@/terminal/metrics"
import type { Progress } from "@/terminal/signals"
import { DEFAULT_PREDICT, PREDICT_SETTINGS, type PredictSetting } from "@/terminal/predict"
import { keptFontSize } from "@/terminal/font-size"

export const PREDICT_KEY = "caudra-terminal-predict"
export const MODE_KEY = "caudra-terminal-mode"
export const FONT_SIZE_KEY = "caudra-terminal-font-size"

/** Opens the socket of `node`'s terminal `id` with a ticket. */
export type OpenNodeTerminalSocket = (id: number, ticket: string, events: SocketEvents, node: NodeId) => TerminalSocket

export interface TerminalDeps {
  fetch: Fetch
  storage: TokenStorage
  setTimeout: (run: () => void, ms: number) => () => void
  openTerminalSocket?: OpenNodeTerminalSocket
  /** The server the default terminal sockets reach. */
  server: ServerAddress
  /** A development build, which always keeps the terminal metrics. */
  dev?: boolean
}

/** What a terminal's programs said of it through OSC and BEL. */
export interface TerminalStatus {
  title: string | null
  cwd: string | null
  progress: Progress | null
  /** It rang or notified while hidden, and has not shown since. */
  attention: boolean
  /** It shows the latest screen rather than every byte. */
  sync: boolean
}

export const NO_STATUS: TerminalStatus = { title: null, cwd: null, progress: null, attention: false, sync: false }

export function terminalKey(id: number, node: NodeId): string {
  return `${node}/${id}`
}

export interface TerminalsState {
  /** The terminals of the server's own node and of every linked machine
   * that runs them for this server. */
  terminals: TerminalInfo[]
  terminalError: string | null
  /** Lists one machine on request. Without a node, refreshes linked machines
   * only, since the event stream tells the server's own. */
  refreshTerminals: (node?: NodeId) => Promise<void>
  /** Shows the terminals the event stream told `node` runs. */
  hearTerminals: (node: NodeId, terminals: TerminalInfo[]) => void
  /** Starts a terminal in `cwd` on `node`, the server's own unless given,
   * running the server's Caudra on session `resume` when there is one, and
   * shows it in a tab, in pane `group` when given. Answers the terminal, or
   * why it did not start. */
  openTerminal: (cwd: string, resume?: string, node?: NodeId, group?: GroupId) => Promise<TerminalInfo | string>
  /** Shows `terminal`, which started another way, as inside a computer, in a focused tab, in pane
   * `group` when given. */
  showStartedTerminal: (terminal: TerminalInfo, group?: GroupId) => void
  /** Starts a terminal where [`terminalBeside`] places one beside `node`'s terminal `id`, and shows it as
   * [`openTerminal`] does. Answers the terminal, or why it did not start. */
  openTerminalBeside: (id: number, node: NodeId, group?: GroupId) => Promise<TerminalInfo | string>
  /** Answers why the terminal did not close, null once it did. */
  closeTerminal: (id: number, node?: NodeId) => Promise<string | null>
  /** Opens the session in Caudra's terminal UI in a new terminal, once the
   * chat here let go of it, in the pane its chat tab was in. */
  openInTerminal: (sessionId: string) => Promise<void>
  /** Streams `node`'s terminal `id` to `screen` until the link is disposed,
   * in the mode [`terminalMode`] starts it in. */
  linkTerminal: (id: number, screen: Screen, node?: NodeId) => TerminalLink
  /** Moves each linked terminal's open socket to a better route that just
   * opened, as [`TerminalLink.supersede`] does. */
  moveTerminalSockets: () => void
  resizeTerminal: (id: number, size: TerminalSize, node?: NodeId) => void
  /** Opens `file`, which `node`'s terminal `id` printed, beside the
   * terminal, or answers why it does not open. */
  openClickedFile: (id: number, node: NodeId, file: FileRef) => Promise<string | null>
  /** Finds `file`, which `node`'s terminal `id` printed, as the server
   * resolves it from where the terminal said it is, or answers why it does
   * not open. */
  resolveClickedFile: (id: number, node: NodeId, file: FileRef) => Promise<OpenTarget | string>
  /** Keyed by [`terminalKey`]; a terminal nothing was said of has none. */
  terminalStatus: Record<string, TerminalStatus>
  updateTerminalStatus: (id: number, node: NodeId, change: Partial<TerminalStatus>) => void
  /** When every terminal shows typing before the shell echoes it, kept
   * in this browser. */
  terminalPredict: PredictSetting
  setTerminalPredict: (setting: PredictSetting) => void
  /** When every terminal shows the latest screen rather than every byte,
   * kept in this browser. */
  terminalMode: ModeSetting
  setTerminalMode: (setting: ModeSetting) => void
  /** The text size of every terminal, which a pinch sets, kept in this
   * browser. */
  terminalFontSize: number
  setTerminalFontSize: (size: number) => void
  /** Keeps the keyboard where it is when `node`'s terminal `id` next comes to the front, as for one an agent opened. */
  holdTerminalKeyboard: (id: number, node: NodeId) => void
  /** Whether `node`'s terminal `id` keeps the keyboard where it is as it comes to the front, which it does once. */
  takeTerminalKeyboardHold: (id: number, node: NodeId) => boolean
}

/** Where a new terminal beside another opens: inside the same computer, in its user's home, or on the same machine
 * in the directory the other is in now. */
export type TerminalPlace = { kind: "computer"; node: NodeId; computer: string } | { kind: "machine"; node: NodeId; cwd: string }

/** Where a new terminal beside `node`'s terminal `id` opens, null while its directory is unknown. */
export function terminalBeside(state: Pick<AppState, "terminals" | "terminalStatus">, id: number, node: NodeId): TerminalPlace | null {
  const terminal = state.terminals.find((listed) => listed.id === id && nodeOf(listed) === node)
  if (terminal?.computer !== undefined) return { kind: "computer", node, computer: terminal.computer }
  const cwd = state.terminalStatus[terminalKey(id, node)]?.cwd ?? terminal?.cwd
  return cwd === undefined ? null : { kind: "machine", node, cwd }
}

export const NO_PLACE_REFUSAL = "The terminal has not said which directory it is in."
export const NOT_LINKED_REFUSAL = "This machine is not linked now."
export const NO_TERMINALS_REFUSAL = "This machine runs no terminals for this server."

/** The terminals the tabs show: every node's but a revoked one's, which
 * the page cannot reach again. */
export function shownTerminals(state: AppState): TerminalInfo[] {
  return state.terminals.filter((terminal) => !isRevoked(state, nodeOf(terminal)))
}

/** Why `node` starts no terminal for this server now, or null when it does. */
export function newTerminalRefusal(state: AppState, node: NodeId): string | null {
  if (node === SELF_NODE) return null
  const machine = remoteMachines(state).find((linked) => linked.id === node)
  if (machine === undefined || !machineReachable(state, node)) return NOT_LINKED_REFUSAL
  return servesTerminals(machine) ? null : NO_TERMINALS_REFUSAL
}

export const EPHEMERAL_REFUSAL =
  "This server keeps its sessions only while it runs, and Caudra in a terminal does not find them."
export const RECONNECTING_REFUSAL = "The chat is reconnecting to the server. Try again once it is back."
export const CLOSED_REFUSAL = "The server closed it so its worktree could be removed. Reopen it first."
export const ELSEWHERE_REFUSAL = "It runs on another machine, and the terminals here run on the server's."

/** Why the session cannot open in a terminal now, or `null` when it can.
 * A session the chat holds opens once it let go, which takes the chat's
 * connection; one another process holds, only after that process exits. */
export function terminalRefusal(
  state: Pick<AppState, "info" | "chatConnection">,
  session: ChatSession
): string | null {
  if (state.info?.ephemeral === true) {
    return EPHEMERAL_REFUSAL
  }
  if (nodeOf(session) !== SELF_NODE) {
    return ELSEWHERE_REFUSAL
  }
  if (session.readiness === "ready" && state.chatConnection !== "open") {
    return RECONNECTING_REFUSAL
  }
  if (session.cwd === null) {
    return "Where the session runs is not known yet."
  }
  if (session.readiness === "closed") {
    return CLOSED_REFUSAL
  }
  if (session.readiness === "held") {
    return "Another process holds it open. Quit it there first."
  }
  if (session.readiness === "loading") {
    return "The session is still loading."
  }
  if (session.turn !== null) {
    return "Stop the running turn first."
  }
  return null
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** The setting `storage` keeps under `key`, or `fallback` for none it
 * knows. */
function saved<Setting extends string>(storage: TokenStorage, key: string, settings: readonly Setting[], fallback: Setting): Setting {
  try {
    const kept = storage.getItem(key)
    return settings.find((setting) => setting === kept) ?? fallback
  } catch {
    return fallback
  }
}

function savedFontSize(storage: TokenStorage): number {
  try {
    return keptFontSize(storage.getItem(FONT_SIZE_KEY))
  } catch {
    return keptFontSize(null)
  }
}

function keep(storage: TokenStorage, key: string, setting: string) {
  try {
    storage.setItem(key, setting)
  } catch {
    // Private browsing and full storage keep the setting for this page only.
  }
}

function serverSockets(server: ServerAddress): OpenNodeTerminalSocket {
  return (id, ticket, events, node) => openTerminalSocket(terminalSocketUrl(server, id, node), ticket, events)
}

export function terminalTab(id: number, node: NodeId): CenterTab {
  return { kind: "terminal", id, node }
}

function isTerminal(terminal: TerminalInfo, id: number, node: NodeId): boolean {
  return terminal.id === id && nodeOf(terminal) === node
}

export function createTerminalsSlice(deps: TerminalDeps): StateCreator<AppState, [], [], TerminalsState> {
  return (set, get) => {
    const api = (node: NodeId) => terminalsApi(deps.fetch, deps.storage, node)
    const openSocket = deps.openTerminalSocket ?? serverSockets(deps.server)
    const metrics = actionLogEnabled(deps.storage, deps.dev ?? false) ? new Map<string, TerminalMetrics>() : null
    /** The links not disposed yet. */
    const links = new Set<TerminalLink>()
    /** By [`terminalKey`], the terminals that keep the keyboard where it is the next time they come to the front. */
    const keyboardHeld = new Set<string>()
    /** By [`terminalKey`], the exited login shells being closed. */
    const closing = new Set<string>()
    if (metrics !== null) exposeTerminalMetrics(globalThis, metrics, () => performance.now())
    function measured(id: number, node: NodeId): TerminalMetrics | undefined {
      if (metrics === null) return undefined
      const measuring = new TerminalMetrics()
      metrics.set(terminalKey(id, node), measuring)
      return measuring
    }

    function remove(id: number, node: NodeId) {
      const { [terminalKey(id, node)]: _, ...terminalStatus } = get().terminalStatus
      metrics?.delete(terminalKey(id, node))
      set({ terminals: get().terminals.filter((terminal) => !isTerminal(terminal, id, node)), terminalStatus })
      get().reconcileCenterTabs((tab) => tab.kind === "terminal" && tab.id === id && tab.node === node, [])
    }

    function ended(id: number, node: NodeId) {
      set({
        terminals: get().terminals.map((terminal) =>
          isTerminal(terminal, id, node) ? { ...terminal, exited: true } : terminal
        ),
      })
      closeLoggedOut()
    }

    /** Closes each login shell that exited, as Ctrl+D or `exit` leaves it, which closes its tab on every page. A
     * terminal that ran a command stays, so its last output can still be read. */
    function closeLoggedOut() {
      for (const terminal of shownTerminals(get())) {
        const node = nodeOf(terminal)
        const key = terminalKey(terminal.id, node)
        if (!terminal.exited || terminal.command !== null || closing.has(key)) continue
        closing.add(key)
        void get().closeTerminal(terminal.id, node).finally(() => closing.delete(key))
      }
    }

    /** Gives each terminal shown a tab, in the layout shown when its scope
     * holds the terminal's directory, and closes the tabs of those
     * `answered` nodes no longer run. */
    function reconcile(answered: NodeId[]) {
      const shown = shownTerminals(get())
      get().reconcileCenterTabs(
        (tab) =>
          tab.kind === "terminal" &&
          (answered.includes(tab.node) || isRevoked(get(), tab.node)) &&
          !shown.some((terminal) => isTerminal(terminal, tab.id, tab.node)),
        shown.filter(inScope).map((terminal) => terminalTab(terminal.id, nodeOf(terminal)))
      )
    }

    /** A terminal inside a computer has its directory in the computer, which no project on the node holds. */
    function inScope(terminal: TerminalInfo): boolean {
      return terminal.computer === undefined ? scopeHolds(get(), nodeOf(terminal), terminal.cwd) : get().group === null
    }

    function showStartedTerminal(terminal: TerminalInfo, group?: GroupId) {
      const node = nodeOf(terminal)
      set({ terminals: [...get().terminals.filter((known) => !isTerminal(known, terminal.id, node)), terminal], terminalError: null })
      get().openCenterTab(terminalTab(terminal.id, node), { group, focus: true })
    }

    /** Lists the terminals of every linked machine that runs them. One that
     * does not answer keeps what it listed before. */
    async function refreshTerminals(node?: NodeId) {
      if (node !== undefined) {
        hearTerminals(node, await api(node).list())
        return
      }
      const nodes = linkedMachines(get()).filter(servesTerminals).map((node) => node.id)
      const lists = await Promise.allSettled(nodes.map((node) => api(node).list()))
      const answered = nodes.filter((_, index) => lists[index]!.status === "fulfilled")
      const listed = lists.flatMap((list) => (list.status === "fulfilled" ? list.value : []))
      set({ terminals: [...get().terminals.filter((terminal) => !answered.includes(nodeOf(terminal))), ...listed] })
      reconcile(answered)
      closeLoggedOut()
    }

    function hearTerminals(node: NodeId, listed: TerminalInfo[]) {
      const others = get().terminals.filter((terminal) => nodeOf(terminal) !== node)
      set({
        terminals: node === SELF_NODE ? [...listed, ...others] : [...others, ...listed.map((terminal) => ({ ...terminal, node }))],
        ...(node === SELF_NODE ? { terminalError: null } : {}),
      })
      reconcile([node])
      closeLoggedOut()
    }

    return {
      terminals: [],
      terminalError: null,
      refreshTerminals,
      hearTerminals,
      showStartedTerminal,
      openTerminal: async (cwd, resume, node = SELF_NODE, group) => {
        try {
          const terminal = await api(node).open(cwd, resume)
          showStartedTerminal(terminal, group)
          return terminal
        } catch (error) {
          set({ terminalError: message(error) })
          return message(error)
        }
      },
      openTerminalBeside: async (id, node, group) => {
        const place = terminalBeside(get(), id, node)
        if (place === null) return NO_PLACE_REFUSAL
        if (place.kind === "machine") return get().openTerminal(place.cwd, undefined, node, group)
        const opened = await get().openComputerTerminal(node, place.computer, group)
        return isComputerRefusal(opened) ? opened.error : opened
      },
      closeTerminal: async (id, node = SELF_NODE) => {
        try {
          await api(node).close(id)
        } catch (error) {
          if (!(error instanceof TerminalGone)) {
            set({ terminalError: message(error) })
            return message(error)
          }
        }
        remove(id, node)
        return null
      },
      openInTerminal: async (sessionId) => {
        const session = get().sessions[sessionId]
        if (session === undefined || session.cwd === null || terminalRefusal(get(), session) !== null) {
          return
        }
        const group = groupOf(get().center, chatTabId(sessionId))
        try {
          if (session.readiness === "ready") {
            await get().release(sessionId)
          }
        } catch (error) {
          set({ terminalError: message(error) })
          return
        }
        await get().openTerminal(session.cwd, sessionId, SELF_NODE, group)
      },
      linkTerminal: (id, screen, node = SELF_NODE) => {
        const link: TerminalLink = new TerminalLink(id, screen, {
          ticket: api(node).ticket,
          openSocket: (terminal, ticket, events) => openSocket(terminal, ticket, events, node),
          setTimeout: deps.setTimeout,
          now: () => performance.now(),
          ended: (terminal) => ended(terminal, node),
          moded: (terminal, mode) => get().updateTerminalStatus(terminal, node, { sync: mode === SYNC_MODE }),
          metrics: measured(id, node),
          released: () => links.delete(link),
        }, get().terminalMode)
        links.add(link)
        return link
      },
      holdTerminalKeyboard: (id, node) => void keyboardHeld.add(terminalKey(id, node)),
      takeTerminalKeyboardHold: (id, node) => keyboardHeld.delete(terminalKey(id, node)),
      moveTerminalSockets: () => {
        for (const link of links) void link.supersede()
      },
      resizeTerminal: (id, size, node = SELF_NODE) => {
        api(node).resize(id, size).catch((error: unknown) => {
          if (error instanceof TerminalGone) {
            ended(id, node)
          } else {
            console.debug("Caudra did not resize the terminal", error)
          }
        })
      },
      openClickedFile: async (id, node, file) => {
        const target = await get().resolveClickedFile(id, node, file)
        if (typeof target === "string") return target
        get().openFromTerminal(tabId(terminalTab(id, node)), node, target)
        return null
      },
      resolveClickedFile: async (id, node, file) => {
        let notice: OpenNotice
        try {
          notice = await api(node).resolveFile(id, file, get().terminalStatus[terminalKey(id, node)]?.cwd ?? null)
        } catch (error) {
          return message(error)
        }
        return "openRefused" in notice ? refusedText(notice.openRefused) : notice.open
      },
      terminalStatus: {},
      updateTerminalStatus: (id, node, change) => {
        const key = terminalKey(id, node)
        const before = get().terminalStatus[key] ?? NO_STATUS
        const after = { ...before, ...change }
        if (Object.entries(change).every(([field, value]) => before[field as keyof TerminalStatus] === value)) return
        set({ terminalStatus: { ...get().terminalStatus, [key]: after } })
      },
      terminalPredict: saved(deps.storage, PREDICT_KEY, PREDICT_SETTINGS, DEFAULT_PREDICT),
      setTerminalPredict: (setting) => {
        set({ terminalPredict: setting })
        keep(deps.storage, PREDICT_KEY, setting)
      },
      terminalMode: saved(deps.storage, MODE_KEY, MODE_SETTINGS, DEFAULT_MODE),
      setTerminalMode: (setting) => {
        set({ terminalMode: setting })
        keep(deps.storage, MODE_KEY, setting)
      },
      terminalFontSize: savedFontSize(deps.storage),
      setTerminalFontSize: (size) => {
        set({ terminalFontSize: size })
        keep(deps.storage, FONT_SIZE_KEY, String(size))
      },
    }
  }
}
