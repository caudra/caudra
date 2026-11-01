import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"
import { TerminalGone } from "@/terminal/link"
import { SELF_PREFIX } from "@/lib/node"

export const TERMINALS_PATH = `${SELF_PREFIX}/terminals`
const NOT_FOUND = 404

/** A terminal the server runs, as it lists them. */
export interface TerminalInfo {
  id: number
  cwd: string
  command: string | null
  exited: boolean
}

export interface TerminalsApi {
  list: () => Promise<TerminalInfo[]>
  /** Starts a login shell in `cwd`, or the server's Caudra on session
   * `resume`. */
  open: (cwd: string, resume?: string) => Promise<TerminalInfo>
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
    open: async (cwd, resume) =>
      (await (await call(TERMINALS_PATH, "POST", { cwd, resume })).json()) as TerminalInfo,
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
