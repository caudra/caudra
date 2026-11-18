import type { StateCreator } from "zustand/vanilla"

import { compileReview, noteCount, NO_REVIEW_NOTES, type ReviewNote } from "@/chat/review"
import { textAttachment } from "@/composer/draft"
import type { AppState } from "@/store"

export interface ReviewState {
  reviewNotes: Record<string, ReviewNote[]>
  saveReviewNote: (sessionId: string, note: ReviewNote) => void
  deleteReviewNote: (sessionId: string, id: string) => void
  discardReview: (sessionId: string) => void
  composeReview: (sessionId: string) => boolean
}

export const createReviewSlice: StateCreator<AppState, [], [], ReviewState> = (set, get) => ({
  reviewNotes: {},
  saveReviewNote: (sessionId, note) => set((state) => {
    const notes = state.reviewNotes[sessionId] ?? NO_REVIEW_NOTES
    return { reviewNotes: { ...state.reviewNotes, [sessionId]: notes.some((entry) => entry.id === note.id) ? notes.map((entry) => entry.id === note.id ? note : entry) : [...notes, note] } }
  }),
  deleteReviewNote: (sessionId, id) => set((state) => ({ reviewNotes: { ...state.reviewNotes, [sessionId]: (state.reviewNotes[sessionId] ?? NO_REVIEW_NOTES).filter((note) => note.id !== id) } })),
  discardReview: (sessionId) => set((state) => {
    const { [sessionId]: _, ...reviewNotes } = state.reviewNotes
    return { reviewNotes }
  }),
  composeReview: (sessionId) => {
    const notes = get().reviewNotes[sessionId] ?? NO_REVIEW_NOTES
    if (!notes.length || !get().addAttachments(sessionId, [{ ...textAttachment(compileReview(notes)), inline: true, name: `Review · ${noteCount(notes.length)}` }])) return false
    get().discardReview(sessionId)
    return true
  },
})
