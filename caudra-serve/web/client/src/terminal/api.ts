import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"
import { TerminalGone } from "@/terminal/link"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { PLACE_SEPARATOR } from "@/projects/api"
import type { FileRef } from "@/terminal/file-links"
import { openNoticeSchema, type OpenNotice } from "@/terminal/open"

const NOT_FOUND = 404

/** A terminal the server runs, as it lists them. */
export interface TerminalInfo {
  id: number
  cwd: string
  command: string | null
  exited: boolean
  /** The node that runs it, the server's own when absent. */
  node?: NodeId
  /** The computer it runs inside, whose file system `cwd` is in; absent for one on the node itself. */
  computer?: string
}

/** What a terminal's tab is named: its computer, else its command, else its directory's name. */
export function terminalLabel({ cwd, command, computer }: Pick<TerminalInfo, "cwd" | "command" | "computer">): string {
  return computer ?? command ?? baseName(cwd)
}

/** A terminal by its number, for one whose programs named it nothing. */
export function terminalName(id: number): string {
  return `Terminal ${id}`
}

/** What the tab of terminal `id` inside `computer` is named: the computer, then the title its programs gave it, else
 * its number, so two in one computer tell apart. */
export function computerTerminalLabel(computer: string, id: number, title: string | null): string {
  return `${computer}${PLACE_SEPARATOR}${title || terminalName(id)}`
}

/** A terminal's size in cells, and in CSS pixels as its renderer measured
 * it, 0 before it did: the server sizes pictures with it as the page does. */
export interface TerminalSize {
  cols: number
  rows: number
  cellWidth: number
  cellHeight: number
  pixelWidth: number
  pixelHeight: number
}

export interface TerminalsApi {
  list: () => Promise<TerminalInfo[]>
  /** Starts a login shell in `cwd`, or the server's Caudra on session
   * `resume`. */
  open: (cwd: string, resume?: string) => Promise<TerminalInfo>
  resize: (id: number, size: TerminalSize) => Promise<void>
  close: (id: number) => Promise<void>
  /** Throws [`TerminalGone`] once the server no longer runs `id`. */
  ticket: (id: number) => Promise<string>
  /** Where `file`, named in the output of terminal `id` while it was in
   * `cwd`, opens, or why it does not. */
  resolveFile: (id: number, file: FileRef, cwd: string | null) => Promise<OpenNotice>
}

export function terminalsPath(node?: NodeId): string {
  return `${nodePrefix(node)}/terminals`
}

export function terminalPath(id: number, node?: NodeId): string {
  return `${terminalsPath(node)}/${id}`
}

/** A node's terminal routes, as the signed-in browser. */
export function terminalsApi(fetch: Fetch, storage: TokenStorage, node: NodeId): TerminalsApi {
  const terminals = terminalsPath(node)
  async function call(path: string, method: string, body?: unknown): Promise<Response> {
    const token = storage.getItem(DEVICE_TOKEN)
    const response = await fetch(path, {
      method,
      redirect: "error",
      headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    })
    if (response.status === NOT_FOUND && path !== terminals) {
      throw new TerminalGone((await response.text()) || `${response.status}`)
    }
    if (!response.ok) {
      throw new Error((await response.text()) || `${response.status} ${response.statusText}`)
    }
    return response
  }
  /** What `node` runs, naming the node when it is not the server's own. */
  const placed = (terminal: TerminalInfo): TerminalInfo => (node === SELF_NODE ? terminal : { ...terminal, node })
  return {
    list: async () => ((await (await call(terminals, "GET")).json()) as TerminalInfo[]).map(placed),
    open: async (cwd, resume) => placed((await (await call(terminals, "POST", { cwd, resume })).json()) as TerminalInfo),
    resize: async (id, size) => {
      await call(terminalPath(id, node), "PUT", size)
    },
    close: async (id) => {
      await call(terminalPath(id, node), "DELETE")
    },
    ticket: async (id) =>
      ((await (await call(`${terminalPath(id, node)}/ticket`, "POST")).json()) as { ticket: string }).ticket,
    resolveFile: async (id, file, cwd) =>
      openNoticeSchema.parse(await (await call(`${terminalPath(id, node)}/open`, "POST", { ...file, cwd })).json()),
  }
}
