import type { AvailableCommand } from "@agentclientprotocol/sdk"
import type { StateCreator } from "zustand/vanilla"
import { z } from "zod"

import type { ModelCatalog } from "@/composer/catalog"
import {
  EMPTY_DRAFT,
  MAX_TEXT_BYTES,
  byteLength,
  draftRefusal,
  hasPrompt,
  promptBlocks,
  promptLabel,
  type Draft,
  type Delivery,
} from "@/composer/draft"
import { fileProvider, type FileProvider } from "@/composer/suggestions"
import { signedIn } from "@/lib/api"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

export const COMPOSER_STORAGE = "caudra-composer-drafts-v1"
export const HISTORY_LIMIT = 40
export const DRAFT_SESSION_LIMIT = 30
export const QUEUE_LIMIT = 20
const PERSISTED_TEXT_LIMIT = 32 * 1024
const STORAGE_LIMIT = 2 * 1024 * 1024
const savedSchema = z
  .record(
    z.string(),
    z.object({
      text: z.string().max(MAX_TEXT_BYTES),
      history: z.array(z.string().max(PERSISTED_TEXT_LIMIT)).max(HISTORY_LIMIT),
    })
  )
  .refine((value) => Object.keys(value).length <= DRAFT_SESSION_LIMIT)
type SavedDrafts = z.infer<typeof savedSchema>
export interface QueuedPrompt {
  id: string
  draft: Draft
  editText: string | null
}

export interface ComposerState {
  drafts: Record<string, Draft>
  promptHistory: Record<string, string[]>
  queuedPrompts: Record<string, QueuedPrompt[]>
  pausedQueues: Record<string, boolean>
  commands: Record<string, AvailableCommand[]>
  modelCatalog: ModelCatalog | null
  delivery: Delivery
  draftStorageError: string | null
  findFiles: FileProvider
  setDraft: (sessionId: string, draft: Draft) => void
  submitDraft: (sessionId: string, draft: Draft, delivery: Delivery) => boolean
  removeQueued: (sessionId: string, id: string) => void
  editQueued: (sessionId: string, id: string, text: string) => boolean
  setQueuedEdit: (sessionId: string, id: string, text: string | null) => void
  drainQueue: (sessionId: string) => void
  pauseQueue: (sessionId: string) => void
  resumeQueue: (sessionId: string) => void
  setDelivery: (delivery: Delivery) => void
}

export function remember(history: string[], text: string): string[] {
  return text.trim() ? [text, ...history.filter((entry) => entry !== text)].slice(0, HISTORY_LIMIT) : history
}

export function recall(history: string[], index: number, direction: -1 | 1): { text: string; index: number } {
  const next = Math.max(-1, Math.min(history.length - 1, index + direction))
  return { text: next < 0 ? "" : history[next], index: next }
}

export function createComposerSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], ComposerState> {
  let saved: SavedDrafts = {}
  try {
    const raw = storage.getItem(COMPOSER_STORAGE)
    if (raw && byteLength(raw) <= STORAGE_LIMIT) saved = savedSchema.parse(JSON.parse(raw))
  } catch {
    /* A malformed draft must not prevent sign-in. */
  }
  return (set, get) => {
    function persist(sessionId: string) {
      const { drafts, promptHistory } = get()
      const ids = [sessionId, ...Object.keys(drafts).filter((id) => id !== sessionId)].slice(
        0,
        DRAFT_SESSION_LIMIT
      )
      const entries: SavedDrafts = {}
      let size = 2
      for (const id of ids) {
        const entry: SavedDrafts[string] = {
          text: drafts[id]?.text ?? "",
          history: [],
        }
        if (entry.text.length > MAX_TEXT_BYTES) continue
        let entrySize = byteLength(JSON.stringify(entry)) + byteLength(JSON.stringify(id)) + 2
        if (size + entrySize > STORAGE_LIMIT) continue
        for (const text of promptHistory[id] ?? []) {
          if (text.length > PERSISTED_TEXT_LIMIT) continue
          const cost = byteLength(JSON.stringify(text)) + 1
          if (size + entrySize + cost > STORAGE_LIMIT) break
          entry.history.push(text)
          entrySize += cost
        }
        size += entrySize
        entries[id] = entry
      }
      try {
        storage.setItem(COMPOSER_STORAGE, JSON.stringify(entries))
        set({
          draftStorageError: entries[sessionId]
            ? null
            : "This draft is too large to save. Keep this tab open.",
        })
      } catch {
        set({ draftStorageError: "This browser could not save the draft. Keep this tab open." })
      }
    }

    return {
      drafts: Object.fromEntries(
        Object.entries(saved).map(([id, entry]) => [id, { text: entry.text, attachments: [] }])
      ),
      promptHistory: Object.fromEntries(Object.entries(saved).map(([id, entry]) => [id, entry.history])),
      queuedPrompts: {},
      pausedQueues: {},
      commands: {},
      modelCatalog: null,
      delivery: "queue",
      draftStorageError: null,
      findFiles: fileProvider(signedIn(fetch, storage)),
      setDraft: (sessionId, draft) => {
        set({ drafts: { ...get().drafts, [sessionId]: draft } })
        persist(sessionId)
      },
      submitDraft: (sessionId, draft, delivery) => {
        const state = get()
        const session = state.sessions[sessionId]
        if (
          !session ||
          session.readiness !== "ready" ||
          state.chatConnection !== "open" ||
          !hasPrompt(draft) ||
          draftRefusal(draft)
        )
          return false
        if (session.turn !== null && delivery === "queue") {
          const queue = state.queuedPrompts[sessionId] ?? []
          if (queue.length >= QUEUE_LIMIT) return false
          set({
            queuedPrompts: {
              ...state.queuedPrompts,
              [sessionId]: [...queue, { id: crypto.randomUUID(), draft, editText: null }],
            },
          })
        } else {
          const sent =
            draft.attachments.length === 0 && state.activeSessionId === sessionId
              ? state.send(draft.text)
              : state.sendContent(sessionId, promptLabel(draft), promptBlocks(draft))
          if (!sent) return false
        }
        set({
          promptHistory: {
            ...get().promptHistory,
            [sessionId]: remember(get().promptHistory[sessionId] ?? [], draft.text),
          },
        })
        get().setDraft(sessionId, EMPTY_DRAFT)
        return true
      },
      removeQueued: (sessionId, id) => {
        set({
          queuedPrompts: {
            ...get().queuedPrompts,
            [sessionId]: (get().queuedPrompts[sessionId] ?? []).filter((item) => item.id !== id),
          },
        })
        get().drainQueue(sessionId)
      },
      setQueuedEdit: (sessionId, id, editText) => {
        set({
          queuedPrompts: {
            ...get().queuedPrompts,
            [sessionId]: (get().queuedPrompts[sessionId] ?? []).map((item) =>
              item.id === id ? { ...item, editText } : item
            ),
          },
        })
        if (editText === null) get().drainQueue(sessionId)
      },
      editQueued: (sessionId, id, text) => {
        const queue = get().queuedPrompts[sessionId] ?? []
        const item = queue.find((item) => item.id === id)
        if (!item || !hasPrompt({ ...item.draft, text }) || draftRefusal({ ...item.draft, text }))
          return false
        set({
          queuedPrompts: {
            ...get().queuedPrompts,
            [sessionId]: queue.map((item) =>
              item.id === id ? { ...item, draft: { ...item.draft, text }, editText: null } : item
            ),
          },
        })
        get().drainQueue(sessionId)
        return true
      },
      drainQueue: (sessionId) => {
        const state = get()
        const session = state.sessions[sessionId]
        const first = state.queuedPrompts[sessionId]?.[0]
        if (
          !first ||
          first.editText !== null ||
          !session ||
          session.turn !== null ||
          session.failure ||
          state.connection === "signed-out" ||
          state.pausedQueues[sessionId]
        )
          return
        if (state.sendContent(sessionId, promptLabel(first.draft), promptBlocks(first.draft)))
          state.removeQueued(sessionId, first.id)
      },
      pauseQueue: (sessionId) => set({ pausedQueues: { ...get().pausedQueues, [sessionId]: true } }),
      resumeQueue: (sessionId) => {
        set({ pausedQueues: { ...get().pausedQueues, [sessionId]: false } })
        get().drainQueue(sessionId)
      },
      setDelivery: (delivery) => set({ delivery }),
    }
  }
}
