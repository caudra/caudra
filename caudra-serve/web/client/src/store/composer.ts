import type { AvailableCommand } from "@agentclientprotocol/sdk"
import type { StateCreator } from "zustand/vanilla"
import { z } from "zod"

import { outboxRefusal } from "@/chat/outbox"
import type { ModelCatalog } from "@/composer/catalog"
import { COMPACT_FEATURE, COMPACT_PROMPT, CONTINUE_PROMPT, offeredCd, offersContinuation, QUEUE_LANES_FEATURE } from "@/acp/controls"
import {
  EMPTY_DRAFT,
  MAX_TEXT_BYTES,
  MAX_ATTACHMENTS,
  byteLength,
  contextAttachment,
  draftRefusal,
  hasPrompt,
  promptBlocks,
  promptLabel,
  unquoted,
  textAttachment,
  type Attachment,
  type Context,
  type Draft,
  type Delivery
} from "@/composer/draft"
import { promptDefers } from "@/composer/lanes"
import { expandedText, referencedPastes } from "@/composer/pastes"
import { fileProvider, type FileProvider } from "@/composer/suggestions"
import { RETURNED_SEPARATOR, withReturned, type ReturnedGuidance } from "@/composer/task-lanes"
import { signedIn } from "@/lib/api"
import type { Notifier } from "@/lib/notifier"
import type { AppState } from "@/store"
import { chatOpenFor, sessionFeatures } from "@/store/chat"
import { controlsOf } from "@/store/controls"
import { sendsLater } from "@/store/nodes"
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
const returnedSchema = z.object({ id: z.string(), text: z.string().max(MAX_TEXT_BYTES), edited: z.boolean() })
const savedAttachmentSchema = z.discriminatedUnion("kind", [
  contextSchema.extend({ kind: z.literal("context") }),
  z.object({ kind: z.literal("text"), name: z.string().max(MAX_TEXT_BYTES), text: z.string().max(MAX_TEXT_BYTES), inline: z.literal(true) }),
])
const savedPastesSchema = z
  .array(z.object({ id: z.number().int().positive(), text: z.string().max(MAX_TEXT_BYTES) }))
  .optional()
  .catch(undefined)
const savedEntrySchema = z.object({
  text: z.string().max(MAX_TEXT_BYTES),
  contexts: z.array(contextSchema).optional(),
  attachments: z.array(savedAttachmentSchema).optional(),
  pastes: savedPastesSchema,
  history: z.array(z.string().max(PERSISTED_TEXT_LIMIT)).max(HISTORY_LIMIT),
  returned: z.record(z.string(), z.array(returnedSchema)).optional()
})
const savedSchema = z
  .record(z.string(), savedEntrySchema.refine(withinTextBudget))
  .refine((value) => Object.keys(value).length <= DRAFT_SESSION_LIMIT)
type SavedDrafts = z.infer<typeof savedSchema>

/** Whether the text `entry` sends, its chips expanded, keeps to the message's text limit. */
function withinTextBudget(entry: z.infer<typeof savedEntrySchema>): boolean {
  const inline = entry.attachments?.filter((item) => item.kind === "text") ?? []
  const texts = [expandedText({ text: entry.text, attachments: [], pastes: entry.pastes }).text, ...inline.map((item) => item.text)]
  return inline.length <= MAX_ATTACHMENTS && texts.reduce((sum, text) => sum + byteLength(text), 0) <= MAX_TEXT_BYTES
}

export interface ComposerState {
  drafts: Record<string, Draft>
  promptHistory: Record<string, string[]>
  serverFeatures: string[]
  commands: Record<string, AvailableCommand[]>
  modelCatalog: ModelCatalog | null
  draftStorageError: string | null
  /** Guidance tasks gave back unread, by session and task id, waiting for a
   * message box. Saved with the drafts, so a reload keeps it. */
  returnedGuidance: Record<string, Record<string, ReturnedGuidance[]>>
  findFiles: FileProvider
  setDraft: (sessionId: string, draft: Draft) => void
  /** Changes the user's draft, not an open queue edit. Returns any send refusal. Incoming content is kept unless `requireSendable` is set. */
  updateOutsideDraft: (sessionId: string, update: (draft: Draft) => Draft, options?: { requireSendable?: boolean; quiet?: boolean }) => string | null
  /** Adds `back` to what task `taskId` gave back, as `withReturned` does. */
  returnGuidance: (sessionId: string, taskId: string, back: readonly ReturnedGuidance[]) => void
  /** The guidance task `taskId` gave back, joined by `RETURNED_SEPARATOR`,
   * which then no longer waits; null when none waits. */
  takeReturnedGuidance: (sessionId: string, taskId: string) => string | null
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

export const CD_ALONE_TEXT = "Send /cd on its own, without attachments."
export const CD_BUSY_TEXT = "Wait for the session to finish or stop it before using /cd."

/** Why `draft` cannot go to `sessionId`, or null when it can: too large, or too much already waits for the connection. */
export function sendRefusal(state: AppState, sessionId: string, draft: Draft): string | null {
  if (/^\/continue(?:\s|$)/.test(draft.text)) {
    const listed = state.commands[sessionId]
    if (offersContinuation(listed)) {
      if (draft.text.trimEnd() !== CONTINUE_PROMPT || draft.attachments.length) return "Send /continue on its own, without text or attachments."
      if (sendsLater(state, sessionId)) return "Reconnect before using /continue."
      if (promptDefers(state.sessions[sessionId]?.turn != null, controlsOf(state, sessionId).queue)) return "Wait for the session to finish or stop it before using /continue."
    } else if (!listed?.some(({ name }) => `/${name}` === CONTINUE_PROMPT)) return "This session does not support /continue."
  }
  if (offeredCd(draft.text, state.commands[sessionId])) {
    if (draft.attachments.length) return CD_ALONE_TEXT
    if (promptDefers(state.sessions[sessionId]?.turn != null, controlsOf(state, sessionId).queue)) return CD_BUSY_TEXT
  }
  return draftRefusal(draft) ?? (sendsLater(state, sessionId) ? outboxRefusal(state.outbox, promptBlocks(draft)) : null)
}

export function returnedOf(state: Pick<ComposerState, "returnedGuidance">, sessionId: string, taskId: string): ReturnedGuidance[] | undefined {
  return state.returnedGuidance[sessionId]?.[taskId]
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
  storage: TokenStorage,
  notify: Notifier
): StateCreator<AppState, [], [], ComposerState> {
  let saved: SavedDrafts = {}
  try {
    const raw = storage.getItem(COMPOSER_STORAGE)
    if (raw && byteLength(raw) <= STORAGE_LIMIT) saved = savedSchema.parse(JSON.parse(raw))
  } catch {
    /* A malformed draft must not prevent sign-in. */
  }
  return (set, get) => {
    /** Saves each session's draft, or the one an open queue edit set aside, so
     * a reload never keeps the edit, and the guidance its tasks gave back. */
    function persist(sessionId: string) {
      const { drafts, promptHistory, returnedGuidance } = get()
      const ids = [...new Set([sessionId, ...Object.keys(drafts), ...Object.keys(returnedGuidance)])].slice(
        0,
        DRAFT_SESSION_LIMIT
      )
      const entries: SavedDrafts = {}
      let size = 2
      let cut = false
      for (const id of ids) {
        const draft = controlsOf(get(), id).queueEdit?.stash ?? drafts[id]
        const attachments = (draft?.attachments ?? []).flatMap((item): z.infer<typeof savedAttachmentSchema>[] =>
          item.kind === "context" ? [{ kind: "context", label: item.name, text: item.text, source: item.source }]
            : item.kind === "text" && item.inline ? [{ kind: "text", name: item.name, text: item.text, inline: true }] : []
        )
        const pastes = draft ? referencedPastes(draft) : []
        const returned = returnedGuidance[id]
        const plain: SavedDrafts[string] = { text: draft?.text ?? "", history: [], ...(returned && { returned }) }
        const whole = { ...plain, ...(attachments.length && { attachments }), ...(pastes.length && { pastes }) }
        const entry = withinTextBudget(whole) ? whole : withinTextBudget(plain) ? plain : { ...plain, text: "" }
        if (id === sessionId) cut = entry !== whole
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
          draftStorageError: entries[sessionId] && !cut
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
        notify.error(refusal)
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
          {
            text: entry.text,
            attachments: entry.attachments?.map((item) => item.kind === "context" ? contextAttachment(item) : { ...textAttachment(item.text), name: item.name, inline: true as const }) ?? (entry.contexts ?? []).map(contextAttachment),
            ...(entry.pastes?.length && { pastes: entry.pastes })
          }
        ])
      ),
      promptHistory: Object.fromEntries(Object.entries(saved).map(([id, entry]) => [id, entry.history])),
      serverFeatures: [],
      commands: {},
      modelCatalog: null,
      draftStorageError: null,
      returnedGuidance: Object.fromEntries(Object.entries(saved).flatMap(([id, entry]) => (entry.returned ? [[id, entry.returned]] : []))),
      findFiles: fileProvider(signedIn(fetch, storage)),
      setDraft: (sessionId, draft) => {
        set({ drafts: { ...get().drafts, [sessionId]: draft } })
        persist(sessionId)
      },
      updateOutsideDraft: (sessionId, update, options) => {
        const edit = controlsOf(get(), sessionId).queueEdit
        const previous = outsideDraft(sessionId)
        const next = update(previous)
        const refusal = draftRefusal(next)
        if (options?.requireSendable && refusal || next === previous) return refusal
        if (edit === null) get().setDraft(sessionId, next)
        else {
          get().patchControls(sessionId, { queueEdit: { ...edit, stash: next } })
          persist(sessionId)
          if (!options?.quiet) notify.message(ADDED_TO_STASH)
        }
        return refusal
      },
      returnGuidance: (sessionId, taskId, back) => {
        if (back.length === 0) return
        const { returnedGuidance } = get()
        const session = returnedGuidance[sessionId] ?? {}
        set({ returnedGuidance: { ...returnedGuidance, [sessionId]: { ...session, [taskId]: withReturned(session[taskId] ?? [], back) } } })
        persist(sessionId)
      },
      takeReturnedGuidance: (sessionId, taskId) => {
        const { returnedGuidance } = get()
        const { [taskId]: taken, ...rest } = returnedGuidance[sessionId] ?? {}
        if (!taken?.length) return null
        const { [sessionId]: _session, ...others } = returnedGuidance
        set({ returnedGuidance: Object.keys(rest).length ? { ...others, [sessionId]: rest } : others })
        persist(sessionId)
        return taken.map((entry) => entry.text).join(RETURNED_SEPARATOR)
      },
      addContext: (sessionId, context) => {
        const quoting = unquoted(outsideDraft(sessionId), [context])
        if (quoting.length === 0) return true
        if (!context.text.trim()) {
          notify.error(EMPTY_CONTEXT)
          return false
        }
        return get().addAttachments(sessionId, quoting)
      },
      addAttachments: (sessionId, attachments) => {
        if (attachments.length === 0) return true
        const refusal = get().updateOutsideDraft(sessionId, (draft) => ({ ...draft, attachments: [...draft.attachments, ...attachments] }), { requireSendable: true })
        if (refusal) notify.error(refusal)
        return refusal === null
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
        const later = sendsLater(state, sessionId)
        if (
          !session ||
          (!later && (session.readiness !== "ready" || !chatOpenFor(state, sessionId))) ||
          !hasPrompt(draft) ||
          sendRefusal(state, sessionId, draft)
        )
          return false
        const { text } = expandedText(draft)
        if (!later && promptDefers(session.turn !== null, controlsOf(state, sessionId).queue) && delivery !== "steer") {
          const compact = text.trim().split(/\s/)[0] === COMPACT_PROMPT
          const features = sessionFeatures(state, sessionId)
          if (compact && !(features.includes(COMPACT_FEATURE) && features.includes(QUEUE_LANES_FEATURE))) return false
          if (!state.queuePrompt(sessionId, promptBlocks(draft), delivery, draft)) return false
        } else {
          const sent =
            draft.attachments.length === 0
              ? state.send(sessionId, text, draft)
              : state.sendContent(sessionId, promptLabel(draft), promptBlocks(draft), draft)
          if (!sent) return false
        }
        set({
          promptHistory: {
            ...get().promptHistory,
            [sessionId]: remember(get().promptHistory[sessionId] ?? [], text)
          }
        })
        if (controlsOf(get(), sessionId).queueNotice !== null) get().patchControls(sessionId, { queueNotice: null })
        get().setDraft(sessionId, EMPTY_DRAFT)
        return true
      }
    }
  }
}
