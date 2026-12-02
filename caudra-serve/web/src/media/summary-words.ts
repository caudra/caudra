/** What change summaries say, apart from their components so the browser specs read it. */
export const SUMMARIZING = "Summarizing the changes…"
export const COPY_SUMMARY = "Copy summary"
export const ADD_SUMMARY = "Add to chat"
export const CALL_CHANGES = "What the call changed"

export function moreChanges(count: number): string {
  return `${count} more`
}
