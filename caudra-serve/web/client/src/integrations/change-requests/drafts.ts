import type { ReviewInput } from "../schema"

export type DraftComment = ReviewInput["comments"][number] & { id: string }
export type ReviewDraft = Omit<ReviewInput, "comments"> & { comments: DraftComment[] }
export const EMPTY_REVIEW: ReviewDraft = { verdict: "comment", body: "", comments: [] }

export function reviewInput(draft: ReviewDraft): ReviewInput {
  return { ...draft, comments: draft.comments.map(({ id: _id, ...comment }) => comment) }
}
