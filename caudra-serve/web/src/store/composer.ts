import type { AvailableCommand } from "@agentclientprotocol/sdk"
import type { StateCreator } from "zustand/vanilla"
import { toast } from "sonner"
import { z } from "zod"

import type { ModelCatalog } from "@/composer/catalog"
import { COMPACT_FEATURE, COMPACT_PROMPT, QUEUE_LANES_FEATURE } from "@/acp/controls"
import {
  EMPTY_DRAFT,
  MAX_TEXT_BYTES,
  byteLength,
  contextAttachment,
  draftRefusal,
  hasPrompt,
  promptBlocks,
  promptLabel,
  unquoted,
  type Attachment,
  type Context,
  type Draft,
  type Delivery
} from "@/composer/draft"
import { promptDefers } from "@/composer/lanes"
import { fileProvider, type FileProvider } from "@/composer/suggestions"
import { signedIn } from "@/lib/api"
import type { AppState } from "@/store"
import { sessionFeatures } from "@/store/chat"
import { controlsOf } from "@/store/controls"
import type { Fetch, TokenStorage } from "@/store/shell"

export const COMPOSER_STORAGE = "caudra-composer-drafts-v1"
export const HISTORY_LIMIT = 40
export const DRAFT_SESSION_LIMIT = 30
const PERSISTED_TEXT_LIMIT = 32 * 1024
const STORAGE_LIMIT = 2 * 1024 * 1024
const EMPTY_CONTEXT = "There is no text to quote."
export const ADDED_TO_STASH = "Added to your draft. It comes back when you finish editing the queued prompt."
const contextSchema = z.object({
  label: z.string(),
  text: z.string(),
  source: z
    .object({
      kind: z.enum(["selection", "file", "browser", "resource"]),
      uri: z.string().optional(),
      line: z.number().int().positive().optional()
    })
    .optional()
})
const savedSchema = z
  .record(
    z.string(),
    z.object({
      text: z.string().max(MAX_TEXT_BYTES),
      contexts: z.array(contextSchema).optional(),
      history: z.array(z.string().max(PERSISTED_TEXT_LIMIT)).max(HISTORY_LIMIT)
    })
  )
  .refine((value) => Object.keys(value).length <= DRAFT_SESSION_LIMIT)
type SavedDrafts = z.infer<typeof savedSchema>

export interface ComposerState {
  drafts: Record<string, Draft>
  promptHistory: Record<string, string[]>
  serverFeatures: string[]
  commands: Record<string, AvailableCommand[]>
  modelCatalog: ModelCatalog | null
  draftStorageError: string | null
  findFiles: FileProvider
  setDraft: (sessionId: string, draft: Draft) => void
  /** Adds `context` from outside the composer, as `addAttachments` does. */
  addContext: (sessionId: string, context: Context) => boolean
  /** Adds every one of `attachments` from outside the composer, or none when
   * the draft would be refused. While a queued prompt is open in the composer
   * they go to the draft its edit set aside, not into the queued prompt. */
  addAttachments: (sessionId: string, attachments: Attachment[]) => boolean
  /** Replaces the attachment with `attachment`'s id, unless the draft would be refused or no longer has it. */
  updateAttachment: (sessionId: string, attachment: Attachment) => boolean
  /** Sends `draft`, or while a prompt sent now waits, queues it next, guides
   * the run with it, or replaces the run with it, as `delivery` says. */
  submitDraft: (sessionId: string, draft: Draft, delivery: Delivery) => boolean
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
    /** Saves each session's draft, or the one an open queue edit set aside, so a reload never keeps the edit. */
    function persist(sessionId: string) {
      const { drafts, promptHistory } = get()
      const ids = [sessionId, ...Object.keys(drafts).filter((id) => id !== sessionId)].slice(
        0,
        DRAFT_SESSION_LIMIT
      )
      const entries: SavedDrafts = {}
      let size = 2
      for (const id of ids) {
        const draft = controlsOf(get(), id).queueEdit?.stash ?? drafts[id]
        const contexts = (draft?.attachments ?? []).flatMap((item) =>
          item.kind === "context" ? [{ label: item.name, text: item.text, source: item.source }] : []
        )
        const entry: SavedDrafts[string] = {
          text: draft?.text ?? "",
          ...(contexts.length && { contexts }),
          history: []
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
            : "This draft is too large to save. Keep this tab open."
        })
      } catch {
        set({ draftStorageError: "This browser could not save the draft. Keep this tab open." })
      }
    }

    function accept(sessionId: string, next: Draft) {
      const refusal = draftRefusal(next)
      if (refusal) {
        toast.error(refusal)
        return false
      }
      get().setDraft(sessionId, next)
      return true
    }

    /** The draft that takes what comes from outside the composer. */
    const outsideDraft = (sessionId: string) => controlsOf(get(), sessionId).queueEdit?.stash ?? get().drafts[sessionId] ?? EMPTY_DRAFT

    return {
      drafts: Object.fromEntries(
        Object.entries(saved).map(([id, entry]) => [
          id,
          { text: entry.text, attachments: (entry.contexts ?? []).map(contextAttachment) }
        ])
      ),
      promptHistory: Object.fromEntries(Object.entries(saved).map(([id, entry]) => [id, entry.history])),
      serverFeatures: [],
      commands: {},
      modelCatalog: null,
      draftStorageError: null,
      findFiles: fileProvider(signedIn(fetch, storage)),
      setDraft: (sessionId, draft) => {
        set({ drafts: { ...get().drafts, [sessionId]: draft } })
        persist(sessionId)
      },
      addContext: (sessionId, context) => {
        const quoting = unquoted(outsideDraft(sessionId), [context])
        if (quoting.length === 0) return true
        if (!context.text.trim()) {
          toast.error(EMPTY_CONTEXT)
          return false
        }
        return get().addAttachments(sessionId, quoting)
      },
      addAttachments: (sessionId, attachments) => {
        const edit = controlsOf(get(), sessionId).queueEdit
        const draft = outsideDraft(sessionId)
        const next = { ...draft, attachments: [...draft.attachments, ...attachments] }
        if (edit === null) return accept(sessionId, next)
        const refusal = draftRefusal(next)
        if (refusal) {
          toast.error(refusal)
          return false
        }
        get().patchControls(sessionId, { queueEdit: { ...edit, stash: next } })
        persist(sessionId)
        toast(ADDED_TO_STASH)
        return true
      },
      updateAttachment: (sessionId, attachment) => {
        const draft = get().drafts[sessionId] ?? EMPTY_DRAFT
        if (!draft.attachments.some((item) => item.id === attachment.id)) return false
        return accept(sessionId, {
          ...draft,
          attachments: draft.attachments.map((item) => (item.id === attachment.id ? attachment : item))
        })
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
        if (promptDefers(session.turn !== null, controlsOf(state, sessionId).queue) && delivery !== "steer") {
          const compact = draft.text.trim().split(/\s/)[0] === COMPACT_PROMPT
          const features = sessionFeatures(state, sessionId)
          if (compact && !(features.includes(COMPACT_FEATURE) && features.includes(QUEUE_LANES_FEATURE))) return false
          if (!state.queuePrompt(sessionId, promptBlocks(draft), delivery, draft)) return false
        } else {
          const sent =
            draft.attachments.length === 0
              ? state.send(sessionId, draft.text, draft)
              : state.sendContent(sessionId, promptLabel(draft), promptBlocks(draft), draft)
          if (!sent) return false
        }
        set({
          promptHistory: {
            ...get().promptHistory,
            [sessionId]: remember(get().promptHistory[sessionId] ?? [], draft.text)
          }
        })
        if (controlsOf(get(), sessionId).queueNotice !== null) get().patchControls(sessionId, { queueNotice: null })
        get().setDraft(sessionId, EMPTY_DRAFT)
        return true
      }
    }
  }
}
