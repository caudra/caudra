import { nodeIdSchema, type NodeId } from "@/lib/node"

/** The scheme of the production app, which links build on unless told another. */
export const PROMPT_LINK_SCHEME = "caudra"
export const NEW_SESSION_PATH = "new"
const SESSION_PATH = /^n\/([^/]+)\/s\/([^/]+)$/
const SCHEMED = /^([a-z][a-z\d+.-]*):\/\/(.*)$/is
const WEB_SCHEMES = new Set(["http", "https"])
const INVALID_SEGMENT = /[/?#\\\u0000-\u001f]/
const EDGE_SLASHES = /^\/+|\/+$/g
const LINK_KEYS = ["prompt", "node", "project", "server"] as const

/** A link that opens the new session screen with `prompt` waiting for the
 * session it starts, on `node` and in `project` when it names them. */
export interface NewSessionLink {
  kind: "new"
  prompt: string
  node?: NodeId
  project?: string
}

/** A link that opens a session's chat with `prompt` in its composer, on
 * the paired server `server` names when it names one. */
export interface SessionLink {
  kind: "session"
  node: NodeId
  session: string
  prompt: string
  server?: string
}

/** A link that fills a composer. It never sends: the user reads the prompt and sends it. */
export type PromptLink = NewSessionLink | SessionLink

/** Query parameters as a router hands them over: one value, several, or none. */
export type LinkParams = Record<string, string | string[] | undefined>

function single(value: string | string[] | undefined): string | undefined {
  return Array.isArray(value) ? value[0] : value
}

/** The prompt a link carries, or "" when it carries none. */
export function linkedPrompt(params: LinkParams): string {
  return single(params.prompt) ?? ""
}

/** The paired server a link names, or undefined when it names none. */
export function linkedServer(params: LinkParams): string | undefined {
  return single(params.server)?.trim() || undefined
}

/** What a new session link asks for: its prompt, and its node and project
 * when they are well formed. */
export function newSessionLink(params: LinkParams): NewSessionLink {
  const node = nodeIdSchema.safeParse(single(params.node))
  const project = single(params.project)?.trim()
  return {
    kind: "new",
    prompt: linkedPrompt(params),
    ...(node.success ? { node: node.data } : {}),
    ...(project ? { project } : {}),
  }
}

/** The place among `places` that a link's `project` names, by id, then name, then root. */
export function linkedPlace<Place extends { id: string; name: string; root: string }>(places: readonly Place[], project: string | undefined): Place | undefined {
  if (project === undefined) return undefined
  return places.find((place) => place.id === project) ?? places.find((place) => place.name === project) ?? places.find((place) => place.root === project)
}

function decoded(segment: string): string | null {
  try {
    const value = decodeURIComponent(segment)
    return value && value !== "." && value !== ".." && !INVALID_SEGMENT.test(value) ? value : null
  } catch {
    return null
  }
}

function pathAndQuery(value: string): { path: string; query: string } | null {
  const schemed = SCHEMED.exec(value)
  if (schemed !== null && WEB_SCHEMES.has(schemed[1]!.toLowerCase())) {
    try {
      const url = new URL(value)
      return { path: url.pathname, query: url.search }
    } catch {
      return null
    }
  }
  const rest = schemed === null ? value : schemed[2]!
  if (schemed === null && !rest.startsWith("/")) return null
  const end = rest.search(/[?#]/)
  const path = end < 0 ? rest : rest.slice(0, end)
  const query = end < 0 || rest[end] === "#" ? "" : rest.slice(end + 1).split("#")[0]!
  return { path, query }
}

/** Reads a prompt link: `<scheme>://new?prompt=…&node=…&project=…` or
 * `<scheme>://n/<node>/s/<session>?prompt=…`, under any scheme, an http(s)
 * address, or a bare path. Null for anything else. */
export function parsePromptLink(value: string): PromptLink | null {
  const parts = pathAndQuery(value.trim())
  if (parts === null) return null
  const path = parts.path.replace(EDGE_SLASHES, "")
  const search = new URLSearchParams(parts.query)
  const params: LinkParams = Object.fromEntries(LINK_KEYS.map((key) => [key, search.get(key) ?? undefined]))
  if (path === NEW_SESSION_PATH) return newSessionLink(params)
  const match = SESSION_PATH.exec(path)
  if (match === null) return null
  const node = nodeIdSchema.safeParse(decoded(match[1]!))
  const session = decoded(match[2]!)
  if (!node.success || session === null) return null
  const server = linkedServer(params)
  return { kind: "session", node: node.data, session, prompt: linkedPrompt(params), ...(server === undefined ? {} : { server }) }
}

/** The link that opens `link`, under `scheme`. */
export function promptLinkUrl(link: PromptLink, scheme = PROMPT_LINK_SCHEME): string {
  const query = Object.entries(link.kind === "new" ? { prompt: link.prompt, node: link.node, project: link.project } : { prompt: link.prompt, server: link.server })
    .filter((entry): entry is [string, string] => entry[1] !== undefined && entry[1] !== "")
    .map(([key, value]) => `${key}=${encodeURIComponent(value)}`)
    .join("&")
  const path = link.kind === "new" ? NEW_SESSION_PATH : `n/${encodeURIComponent(link.node)}/s/${encodeURIComponent(link.session)}`
  return `${scheme}://${path}${query ? `?${query}` : ""}`
}
