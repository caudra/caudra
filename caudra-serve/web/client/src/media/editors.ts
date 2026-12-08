import { nodeOf, type NodeId } from "@/lib/node"
import type { Made } from "@/sessions/send-to"

/** A file an editor shows: its absolute path, and the node whose disk holds it. */
type EditedFile = { path: string; node?: NodeId }

/** Saves what an editor holds to its file, settling once the save ends. */
type Save = () => Promise<unknown>

/** That the path `named` an agent call names, with no link resolved, leads to the file `file`. */
export type Link = { named: string; file: string }

/** The page's open editors that save when an agent call is about to work on their file. */
const open = new Map<Save, EditedFile>()
/** The file each path agent calls named leads to, by node and path, where the two differ. */
const links = new Map<string, string>()
const linkListeners = new Set<() => void>()
let linkRevision = 0
/** What draws the drawing each tab's editor shows for a session, by the tab's id. */
type Attacher = () => Promise<Made | null> | null
const attachers = new Map<string, Attacher>()

/** Has the editor of `file` save through `save` whenever an agent call is about to read or write the
 * file, until the answer is called. */
export function openEditor(file: EditedFile, save: Save): () => void {
  open.set(save, file)
  return () => {
    open.delete(save)
  }
}

/** Has the menu of the tab `tab` add the drawing it shows to a session through `attach`, as the
 * drawing's toolbar does, until the answer is called. */
export function offerAttach(tab: string, attach: Attacher): () => void {
  attachers.set(tab, attach)
  return () => {
    if (attachers.get(tab) === attach) attachers.delete(tab)
  }
}

/** What draws the drawing the tab `tab` shows for a session, when it shows one. */
export function tabAttacher(tab: string): Attacher | undefined {
  return attachers.get(tab)
}

/** Saves what each editor of one of the files `paths` names on `node` holds, by its path or a link
 * to it, settling once each save ended, whether the file took it or not. With `link`, the path the
 * call names leads to that file from now on, and to no other once it is the file itself. */
export async function saveEditors(node: NodeId, paths: readonly string[], link?: Link): Promise<void> {
  if (link) follow(node, link)
  const named = new Set(paths.map((path) => linkedFile(node, path)))
  const saves = [...open].filter(([, file]) => nodeOf(file) === node && named.has(linkedFile(node, file.path))).map(([save]) => save())
  await Promise.allSettled(saves)
}

function follow(node: NodeId, { named, file }: Link) {
  const key = linkKey(node, named)
  if (links.get(key) === (named === file ? undefined : file)) return
  if (named === file) links.delete(key)
  else links.set(key, file)
  linkRevision++
  for (const listener of linkListeners) listener()
}

/** The file the path `path` on `node` leads to, as far as agent calls told: the path itself unless a
 * call named it as a link. */
export function linkedFile(node: NodeId, path: string): string {
  return links.get(linkKey(node, path)) ?? path
}

/** Hears whenever a call tells of a link it had not before, for `useSyncExternalStore`. */
export function subscribeLinks(listener: () => void): () => void {
  linkListeners.add(listener)
  return () => {
    linkListeners.delete(listener)
  }
}

/** Counts the links calls told of, for `useSyncExternalStore`. */
export const knownLinks = (): number => linkRevision

function linkKey(node: NodeId, path: string): string {
  return `${node}\n${path}`
}
