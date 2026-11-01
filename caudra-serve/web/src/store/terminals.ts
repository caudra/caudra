import type { StateCreator } from "zustand/vanilla"

import type { ChatSession } from "@/chat/types"
import { nodeOf, SELF_NODE } from "@/lib/node"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"
import { terminalsApi, type TerminalInfo } from "@/terminal/api"
import {
  openTerminalSocket,
  TerminalGone,
  TerminalLink,
  terminalSocketUrl,
  type OpenTerminalSocket,
  type Screen,
} from "@/terminal/link"

/** Which terminal the tab shows, so a reload shows it again. */
export const SHOWN_TERMINAL = "caudra-shown-terminal"

export type MainView = { kind: "chat" } | { kind: "terminal"; id: number }

export interface TerminalDeps {
  fetch: Fetch
  storage: TokenStorage
  setTimeout: (run: () => void, ms: number) => () => void
  openTerminalSocket?: OpenTerminalSocket
  /** Keeps the shown terminal across a reload of this tab. */
  tabStorage?: TokenStorage
}

export interface TerminalsState {
  terminals: TerminalInfo[]
  view: MainView
  terminalError: string | null
  refreshTerminals: () => Promise<void>
  /** Starts a terminal in `cwd`, running the server's Caudra on session
   * `resume` when there is one, and shows it. */
  openTerminal: (cwd: string, resume?: string) => Promise<void>
  closeTerminal: (id: number) => Promise<void>
  showTerminal: (id: number) => void
  showChat: () => void
  /** Opens the session in Caudra's terminal UI in a new terminal, once the
   * chat here let go of it. */
  openInTerminal: (sessionId: string) => Promise<void>
  /** Streams terminal `id` to `screen` until the link is disposed. */
  linkTerminal: (id: number, screen: Screen) => TerminalLink
  resizeTerminal: (id: number, cols: number, rows: number) => void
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

/** The panel lists and opens the terminals of the server's own node. */
const defaultSocket: OpenTerminalSocket = (id, cursor, ticket, events) =>
  openTerminalSocket(terminalSocketUrl(location, id, cursor, SELF_NODE), ticket, events)

export function createTerminalsSlice(deps: TerminalDeps): StateCreator<AppState, [], [], TerminalsState> {
  return (set, get) => {
    const api = terminalsApi(deps.fetch, deps.storage, SELF_NODE)
    const openSocket = deps.openTerminalSocket ?? defaultSocket
    let restored = false

    function show(view: MainView) {
      set({ view })
      if (view.kind === "terminal") {
        deps.tabStorage?.setItem(SHOWN_TERMINAL, String(view.id))
      } else {
        deps.tabStorage?.removeItem(SHOWN_TERMINAL)
      }
    }

    function remove(id: number) {
      set({ terminals: get().terminals.filter((terminal) => terminal.id !== id) })
      const { view } = get()
      if (view.kind === "terminal" && view.id === id) {
        show({ kind: "chat" })
      }
    }

    function ended(id: number) {
      set({
        terminals: get().terminals.map((terminal) =>
          terminal.id === id ? { ...terminal, exited: true } : terminal
        ),
      })
    }

    return {
      terminals: [],
      view: { kind: "chat" },
      terminalError: null,
      refreshTerminals: async () => {
        try {
          const terminals = await api.list()
          set({ terminals, terminalError: null })
          const { view } = get()
          if (view.kind === "terminal" && !terminals.some((terminal) => terminal.id === view.id)) {
            show({ kind: "chat" })
          }
          if (!restored) {
            restored = true
            const shown = Number(deps.tabStorage?.getItem(SHOWN_TERMINAL) ?? Number.NaN)
            if (terminals.some((terminal) => terminal.id === shown)) {
              show({ kind: "terminal", id: shown })
            }
          }
        } catch (error) {
          set({ terminalError: message(error) })
        }
      },
      openTerminal: async (cwd, resume) => {
        try {
          const terminal = await api.open(cwd, resume)
          set({ terminals: [...get().terminals, terminal], terminalError: null })
          show({ kind: "terminal", id: terminal.id })
        } catch (error) {
          set({ terminalError: message(error) })
        }
      },
      closeTerminal: async (id) => {
        try {
          await api.close(id)
        } catch (error) {
          if (!(error instanceof TerminalGone)) {
            set({ terminalError: message(error) })
            return
          }
        }
        remove(id)
      },
      showTerminal: (id) => show({ kind: "terminal", id }),
      showChat: () => show({ kind: "chat" }),
      openInTerminal: async (sessionId) => {
        const session = get().sessions[sessionId]
        if (session === undefined || session.cwd === null || terminalRefusal(get(), session) !== null) {
          return
        }
        try {
          if (session.readiness === "ready") {
            await get().release(sessionId)
          }
        } catch (error) {
          set({ terminalError: message(error) })
          return
        }
        await get().openTerminal(session.cwd, sessionId)
      },
      linkTerminal: (id, screen) =>
        new TerminalLink(id, screen, {
          ticket: api.ticket,
          openSocket,
          setTimeout: deps.setTimeout,
          ended,
        }),
      resizeTerminal: (id, cols, rows) => {
        api.resize(id, cols, rows).catch((error: unknown) => {
          if (error instanceof TerminalGone) {
            ended(id)
          } else {
            console.debug("Caudra did not resize the terminal", error)
          }
        })
      },
    }
  }
}
