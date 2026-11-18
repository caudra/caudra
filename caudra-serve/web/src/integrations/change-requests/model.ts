import type { ChangeRequest, Comment, Review } from "@/integrations/schema"

export function newestChangeRequest(items: ChangeRequest[]): ChangeRequest | null {
  return items.reduce<ChangeRequest | null>((newest, item) => !newest || Date.parse(item.created_at) > Date.parse(newest.created_at) || (item.created_at === newest.created_at && item.number > newest.number) ? item : newest, null)
}

export function conversationItems(comments: Comment[], reviews: Review[]) {
  return [
    ...comments.map(comment => ({ kind: "comment" as const, id: `comment:${comment.id}`, time: comment.created_at, value: comment })),
    ...reviews.map(review => ({ kind: "review" as const, id: `review:${review.id}`, time: review.submitted_at, value: review })),
  ].sort((a, b) => (a.time ? Date.parse(a.time) : Infinity) - (b.time ? Date.parse(b.time) : Infinity))
}
