import { nodeOf, type NodeId } from "@/lib/node"

/** A file an editor shows: its absolute path, and the node whose disk holds it. */
type EditedFile = { path: string; node?: NodeId }

/** Saves what an editor holds to its file, settling once the save ends. */
type Save = () => Promise<unknown>

/** The page's open editors that save when an agent call is about to work on their file. */
const open = new Map<Save, EditedFile>()

/** Has the editor of `file` save through `save` whenever an agent call is about to read or write the
 * file, until the answer is called. */
export function openEditor(file: EditedFile, save: Save): () => void {
  open.set(save, file)
  return () => {
    open.delete(save)
  }
}

/** Saves what each editor of one of the files `paths` names on `node` holds, settling once each save
 * ended, whether the file took it or not. */
export async function saveEditors(node: NodeId, paths: readonly string[]): Promise<void> {
  const named = new Set(paths)
  const saves = [...open].filter(([, file]) => nodeOf(file) === node && named.has(file.path)).map(([save]) => save())
  await Promise.allSettled(saves)
}
