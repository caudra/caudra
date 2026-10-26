import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"
import { TerminalGone } from "@/terminal/link"

export const TERMINALS_PATH = "/api/terminals"
const NOT_FOUND = 404
/** Words every shell, `cmd.exe` too, takes as they are. */
const SHELL_SAFE = /^[\w.-]+$/

/** A terminal the server runs, as it lists them. */
export interface TerminalInfo {
  id: number
  cwd: string
  command: string | null
  exited: boolean
}

export interface TerminalsApi {
  list: () => Promise<TerminalInfo[]>
  open: (cwd: string, command: string | null) => Promise<TerminalInfo>
  resize: (id: number, cols: number, rows: number) => Promise<void>
  close: (id: number) => Promise<void>
  /** Throws [`TerminalGone`] once the server no longer runs `id`. */
  ticket: (id: number) => Promise<string>
}

export function terminalPath(id: number): string {
  return `${TERMINALS_PATH}/${id}`
}

/** The terminal routes, as the signed-in browser. */
export function terminalsApi(fetch: Fetch, storage: TokenStorage): TerminalsApi {
  async function call(path: string, method: string, body?: unknown): Promise<Response> {
    const token = storage.getItem(DEVICE_TOKEN)
    const response = await fetch(path, {
      method,
      headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    })
    if (response.status === NOT_FOUND && path !== TERMINALS_PATH) {
      throw new TerminalGone((await response.text()) || `${response.status}`)
    }
    if (!response.ok) {
      throw new Error((await response.text()) || `${response.status} ${response.statusText}`)
    }
    return response
  }
  return {
    list: async () => (await (await call(TERMINALS_PATH, "GET")).json()) as TerminalInfo[],
    open: async (cwd, command) =>
      (await (await call(TERMINALS_PATH, "POST", { cwd, command })).json()) as TerminalInfo,
    resize: async (id, cols, rows) => {
      await call(terminalPath(id), "PUT", { cols, rows })
    },
    close: async (id) => {
      await call(terminalPath(id), "DELETE")
    },
    ticket: async (id) =>
      ((await (await call(`${terminalPath(id)}/ticket`, "POST")).json()) as { ticket: string }).ticket,
  }
}

/** `text` as one word to a POSIX shell, and as it is when every shell
 * takes it so. */
export function shellQuote(text: string): string {
  return SHELL_SAFE.test(text) ? text : `'${text.replaceAll("'", `'\\''`)}'`
}

/** The command that opens session `sessionId` in Caudra's terminal UI. */
export function resumeCommand(sessionId: string): string {
  return `caudra --session ${shellQuote(sessionId)}`
}
