import type { IntelRuntime } from "./runtime"
import type { Symbol } from "@/intel/schema"
import { flattenSymbols } from "./symbols"

export function symbolQuery(query: string): { scope: "document" | "workspace"; text: string } | null {
  const trimmed = query.trimStart()
  return trimmed[0] === "@" || trimmed[0] === "#" ? { scope: trimmed[0] === "@" ? "document" : "workspace", text: trimmed.slice(1).trim() } : null
}

export async function searchSymbols(runtime: IntelRuntime, query: NonNullable<ReturnType<typeof symbolQuery>>, path: string | null, signal: AbortSignal, limit: number): Promise<Symbol[]> {
  if (query.scope === "document") {
    if (!path) return []
    const reply = await runtime.query("document-symbols", { path }, { signal, channel: "palette-symbols" })
    return reply?.kind === "documentSymbols" ? flattenSymbols(reply.result).filter(({ symbol }) => symbol.name.toLowerCase().includes(query.text.toLowerCase())).slice(0, limit).map(({ symbol }) => ({ ...symbol, path })) : []
  }
  const reply = await runtime.query("workspace-symbols", { query: query.text, limit }, { signal, channel: "palette-symbols" })
  return reply?.kind === "workspaceSymbols" ? reply.result : []
}
