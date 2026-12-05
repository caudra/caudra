import { framePath, type NodeId } from "@/lib/node"
import type { Send } from "@/lib/api"
import type { FileSource, RevisionSource } from "@/media/model"
import { pageReplySchema, rememberedRemoteSchema, type RemoteContent } from "@/media/schema"
import { sourceUrl, type MediaWorktree } from "@/media/source"
import { instancePath } from "@/nodes/routing"
import { mediaRequest } from "./client"

/** What `remote` asks of a page: the file's remembered choice, or remote content for this page alone. */
export type RemoteChoice = "default" | "once"
export type PageSource = FileSource | RevisionSource
/** Where a node serves one worktree's routes, and the instance that holds it. */
export type PageWorktree = { base: string; instance?: string }
/** A worktree file a page shows: the file at `path`, or one side of a diff of it. */
export type PageFile = {
  worktree: PageWorktree
  path: string
  revision?: Pick<RevisionSource, "target" | "revision" | "base" | "from" | "side">
}
export type Page = { url: string; capability: string; remote: RemoteContent; worktree: PageWorktree }

const JSON_HEADERS = { "Content-Type": "application/json" }
const TEXT_HEADERS = { "Content-Type": "text/plain;charset=utf-8" }
const OWN_INSTANCE = "_"
const FOREIGN_PAGE = "The preview address belongs to another file."

/** The worktree file `source` names, its path relative to the worktree, resolved as other viewers
 * resolve it: through its own worktree, else the one the media is shown in. */
export function pageFile(source: PageSource, tree: MediaWorktree | null, node?: NodeId, instance?: string): PageFile {
  const url = new URL(sourceUrl(source, tree, node, instance), location.origin)
  const route = source.type === "file" ? /\/read$/ : /\/git\/blob$/
  const worktree = { base: url.pathname.replace(route, ""), instance: url.searchParams.get("instance") ?? undefined }
  const path = url.searchParams.get("path") ?? source.path
  if (source.type === "file") return { worktree, path }
  const { target, revision, base, from, side } = source
  return { worktree, path, revision: { target, revision, base, from, side } }
}

function worktreeRoute({ base, instance }: PageWorktree, route: string): string {
  return instancePath(`${base}/${route}`, instance)
}

/** Whether `url` serves `capability`'s page of `file` in its worktree's frame content. */
function servesFile(url: string, capability: string, { worktree, path }: PageFile): boolean {
  const instance = worktree.instance === undefined ? OWN_INSTANCE : encodeURIComponent(worktree.instance)
  const prefix = `${framePath(worktree.base)}/page/${capability}/${instance}/`
  if (!url.startsWith(prefix)) return false
  try {
    return url.slice(prefix.length).split("/").map(decodeURIComponent).join("/") === path
  } catch {
    return false
  }
}

/** Asks the node for a new capability that serves `file`, with `draft` in place of its saved
 * bytes when given. */
export async function mintPage(
  file: PageFile,
  { draft, remote }: { draft?: string; remote: RemoteChoice },
  signal?: AbortSignal,
  send: Send = mediaRequest
): Promise<Page> {
  const response = await send(worktreeRoute(file.worktree, "pages"), {
    method: "POST",
    signal,
    headers: JSON_HEADERS,
    body: JSON.stringify({ path: file.path, revision: file.revision, draft, remote })
  })
  const { url, capability, remote: allowed } = pageReplySchema.parse(await response.json())
  if (!servesFile(url, capability, file)) throw new Error(FOREIGN_PAGE)
  return { url, capability, remote: allowed, worktree: file.worktree }
}

export async function updateDraft(page: Page, draft: string, signal?: AbortSignal, send: Send = mediaRequest) {
  await send(worktreeRoute(page.worktree, `pages/${page.capability}/draft`), {
    method: "PUT",
    signal,
    headers: TEXT_HEADERS,
    body: draft
  })
}

export async function keepPage(page: Page, signal: AbortSignal, send: Send = mediaRequest) {
  await send(worktreeRoute(page.worktree, `pages/${page.capability}/keep`), { method: "POST", signal })
}

/** Lets go of `page` without waiting: the node forgets it here, or once it expires. */
export function releasePage(page: Page, send: Send = mediaRequest) {
  void send(worktreeRoute(page.worktree, `pages/${page.capability}`), { method: "DELETE", keepalive: true }).catch(() => {})
}

export async function remembersRemote(file: Pick<PageFile, "worktree" | "path">, signal?: AbortSignal, send: Send = mediaRequest): Promise<boolean> {
  const route = `remote-content?${new URLSearchParams({ path: file.path })}`
  const response = await send(worktreeRoute(file.worktree, route), { signal })
  return rememberedRemoteSchema.parse(await response.json()).remembered
}

export async function rememberRemote(file: Pick<PageFile, "worktree" | "path">, send: Send = mediaRequest) {
  await send(worktreeRoute(file.worktree, "remote-content"), { method: "PUT", headers: JSON_HEADERS, body: JSON.stringify({ path: file.path }) })
}

export async function forgetRemote(file: Pick<PageFile, "worktree" | "path">, send: Send = mediaRequest) {
  await send(worktreeRoute(file.worktree, "remote-content"), { method: "DELETE", headers: JSON_HEADERS, body: JSON.stringify({ path: file.path }) })
}
