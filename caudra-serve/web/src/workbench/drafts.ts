import { z } from "zod"

import { dirty, type Document } from "@/workbench/model"

const PREFIX = "caudra-workbench-drafts:"
const draftSchema = z.array(z.object({ path: z.string(), draft: z.string(), snapshot: z.object({ kind: z.literal("text"), contents: z.string(), hash: z.string().regex(/^[a-f0-9]{64}$/) }) }))
type Storage = Pick<globalThis.Storage, "getItem" | "setItem" | "removeItem">

export function readDrafts(id: string, storage: Storage): Record<string, Document> {
  try {
    const drafts = draftSchema.parse(JSON.parse(storage.getItem(PREFIX + id) ?? "[]"))
    return Object.fromEntries(drafts.map(draft => [draft.path, { ...draft, revision: 0, saving: false, issue: null, error: null }]))
  } catch { return {} }
}

export function writeDrafts(id: string, documents: Record<string, Document>, storage: Storage): boolean {
  try {
    const drafts = Object.values(documents).filter(dirty).map(({ path, draft, snapshot }) => ({ path, draft, snapshot }))
    if (drafts.length) storage.setItem(PREFIX + id, JSON.stringify(drafts))
    else storage.removeItem(PREFIX + id)
    return true
  } catch { return false }
}
