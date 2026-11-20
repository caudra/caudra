import type { workbenchClient } from "@/workbench/client"
import { ticketSchema } from "@/workbench/schema"
import { INVALID_MESSAGE_CLOSE, openSocket } from "@/transport/socket"
import { enabledSchema, eventSchema, fileInfoSchema, replySchema, type IntelEvent } from "@/intel/schema"

export async function fileInfo(client: ReturnType<typeof workbenchClient>, path: string, signal?: AbortSignal) {
  return fileInfoSchema.parse(await (await client.send(client.url("intel/file", { path }), { signal })).json())
}

export type Operation = "document-symbols" | "workspace-symbols" | "definition" | "references" | "hover" | "completion"
export type Parameters = Record<string, string | number | boolean | undefined>

export function intelClient(client: ReturnType<typeof workbenchClient>) {
  return {
    fileInfo: (path: string, signal?: AbortSignal) => fileInfo(client, path, signal),
    async status() { return enabledSchema.parse(await (await client.send(client.url("intel/status"))).json()) },
    async query(operation: Operation, parameters: Parameters, signal?: AbortSignal) {
      return replySchema.parse(await (await client.send(client.url(`intel/${operation}`, parameters), { signal })).json())
    },
    async connect(receive: (event: IntelEvent) => void) {
      const { ticket } = ticketSchema.parse(await (await client.send(client.url("intel/ticket"), { method: "POST" })).json())
      const url = new URL(client.url("intel/connect"), globalThis.location.origin)
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:"
      const socket = openSocket(url, ["caudra.workbench", `caudra.ticket.${ticket}`])
      socket.addEventListener("message", event => {
        const parsed = (() => { try { return eventSchema.safeParse(JSON.parse(String(event.data))) } catch { return null } })()
        if (!parsed?.success) { socket.close(INVALID_MESSAGE_CLOSE, "Invalid intelligence event"); return }
        receive(parsed.data)
      })
      return socket
    },
  }
}
export type IntelSocket = { readyState: number; send: (data: string) => void; close: (code?: number, reason?: string) => void; addEventListener: (type: "close", listener: () => void) => void }
export type IntelClient = Omit<ReturnType<typeof intelClient>, "connect"> & { connect: (receive: (event: IntelEvent) => void) => Promise<IntelSocket> }
