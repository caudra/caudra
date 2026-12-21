import type { StateCreator } from "zustand/vanilla"

import type { BtwPurpose, SuggestQuestion, SummaryTarget } from "@/acp/btw"
import { btwResult, btwRunId, EMPTY_THREAD, reduceBtw, type BtwAction, type BtwOrigin, type BtwThread } from "@/btw/reducer"
import { applySuggestion } from "@/btw/suggestion"
import { askDraftKey, freshAskDraft } from "@/chat/question"
import type { RequestId } from "@/chat/types"
import type { Draft } from "@/composer/draft"
import { randomId } from "@/lib/random-id"
import { sessionAttention } from "@/sessions/organization"
import type { AppState } from "@/store"

/** Between a draft the message box already held and a summary put after it. */
const DRAFT_SEPARATOR = "\n\n"
/** The panel opened from the plan waiting for approval. */
export const ABOUT_PLAN = "plan"

/** The waiting question the open panel asks about. */
export interface BtwAbout {
  requestId: RequestId
  /** Its form, as `clarify` sends it. */
  context: string
  /** The task whose conversation the side question reads, as the terminal picks it. */
  taskId?: string
  /** What a suggested answer may fill, numbered as `context` numbers them, where one can. */
  questions?: SuggestQuestion[]
}

/** What an ask asks besides a typed question: a catch-up with its focus, a summary for its
 * target, or answers to the questions of the form `requestId` names. */
export type BtwAskOptions =
  | { catchUp: string }
  | { summarize: SummaryTarget }
  | { suggest: SuggestQuestion[]; requestId: RequestId }

export interface BtwState {
  btwThreads: Record<string, BtwThread>
  btwOpen: string | null
  /** What the open panel asks about, or null; a question counts only while it waits. */
  btwAbout: BtwAbout | typeof ABOUT_PLAN | null
  /** Opens the panel of `sessionId`, about the question or the plan `about` names where one is given. */
  setBtwOpen: (sessionId: string | null, about?: BtwAbout | typeof ABOUT_PLAN) => void
  receiveBtw: (sessionId: string, action: BtwAction) => void
  /** Asks about the conversation, about task `taskId` where the session
   * lists `btw/tasks`, or about the form `about` describes where it lists `btw/clarify`. */
  askBtw: (sessionId: string, question: string, taskId?: string, about?: string, options?: BtwAskOptions) => Promise<void>
  /** Stops the side question being answered, naming its native run. */
  stopBtw: (sessionId: string) => Promise<boolean>
  /** Puts the summary the last question offers where the panel opened and closes the panel:
   * the text after the message box's draft, unsent, or the answers on the waiting form,
   * unsubmitted, with their reasons in its note. How many questions a suggestion changed, else null. */
  takeBtwResult: (sessionId: string) => number | null
}

/** What the open panel of `sessionId` asks about, while that question still waits there. */
export function btwAboutOpen(state: AppState, sessionId: string): BtwAbout | undefined {
  const about = state.btwAbout
  if (state.btwOpen !== sessionId || about === null || about === ABOUT_PLAN) return undefined
  return state.sessions[sessionId]?.asks.some((ask) => ask.requestId === about.requestId) ? about : undefined
}

/** Where the open panel of `sessionId` opened, while what it opened from still waits. */
export function btwOrigin(state: AppState, sessionId: string): BtwOrigin {
  if (btwAboutOpen(state, sessionId)) return "question"
  return state.btwAbout === ABOUT_PLAN && sessionAttention(state, sessionId) === "plan" ? "plan" : "chat"
}

function withSummary(draft: Draft, text: string): Draft {
  return { ...draft, text: draft.text.trim() === "" ? text : `${draft.text}${DRAFT_SEPARATOR}${text}` }
}

function purposeOf(options: BtwAskOptions | undefined): BtwPurpose | undefined {
  if (options === undefined) return undefined
  if ("suggest" in options) return { suggest: options.suggest }
  return "catchUp" in options ? { catchUp: { focus: options.catchUp || undefined } } : { summarize: { target: options.summarize } }
}

export function createBtwSlice(): StateCreator<AppState, [], [], BtwState> {
  return (set, get) => ({
    btwThreads: {},
    btwOpen: null,
    btwAbout: null,
    setBtwOpen: (btwOpen, about) => set({ btwOpen, btwAbout: about ?? null }),
    receiveBtw: (sessionId, action) => {
      const threads = get().btwThreads
      set({
        btwThreads: {
          ...threads,
          [sessionId]: reduceBtw(threads[sessionId] ?? EMPTY_THREAD, action)
        }
      })
    },
    askBtw: async (sessionId, question, taskId, about, options) => {
      const { receiveBtw, btwAsk } = get()
      const clarifying = about !== undefined
      const summary = options && ("summarize" in options ? options.summarize : "suggest" in options ? "question" : undefined)
      const catchUp = options !== undefined && "catchUp" in options
      const requestId = options && "suggest" in options ? options.requestId : undefined
      const fresh = !clarifying && !summary && (get().btwThreads[sessionId]?.fresh ?? false)
      const key = randomId()
      receiveBtw(sessionId, { type: "asked", key, question, taskId, clarifying, catchUp, summary, requestId })
      try {
        const { asideId, runId } = await btwAsk(sessionId, options ? "" : question, fresh, taskId, about, purposeOf(options))
        receiveBtw(sessionId, { type: "accepted", key, asideId, runId })
      } catch (error) {
        receiveBtw(sessionId, {
          type: "refused",
          key,
          error: error instanceof Error ? error.message : String(error)
        })
      }
    },
    stopBtw: (sessionId) =>
      get().btwCancel(sessionId, btwRunId(get().btwThreads[sessionId] ?? EMPTY_THREAD)),
    takeBtwResult: (sessionId) => {
      const state = get()
      const about = btwAboutOpen(state, sessionId)
      const result = btwResult(state.btwThreads[sessionId] ?? EMPTY_THREAD, btwOrigin(state, sessionId), about?.requestId)
      if (result === null) return null
      let filled: number | null = null
      if (result.origin === "question") {
        const ask = state.sessions[sessionId]?.asks.find((ask) => ask.requestId === about?.requestId)
        if (result.suggestion === null || ask?.kind !== "question") return null
        const key = askDraftKey(ask)
        const draft = state.askDrafts[sessionId]?.[key] ?? freshAskDraft(ask)
        const applied = applySuggestion(ask.questions, draft.answers, result.suggestion, ask.source === null, draft.note)
        const noted = applied.note !== draft.note
        if (applied.filled > 0 || noted) {
          state.editAsk(sessionId, key, { answers: applied.drafts, note: applied.note, noting: draft.noting || noted })
        }
        filled = applied.filled
      } else {
        state.updateOutsideDraft(sessionId, (draft) => withSummary(draft, result.text))
      }
      state.receiveBtw(sessionId, { type: "used" })
      state.setBtwOpen(null)
      return filled
    }
  })
}
