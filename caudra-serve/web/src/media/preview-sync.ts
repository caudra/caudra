/** Where a preview or its editor is scrolled to: a fraction of the whole height, and for
 * Markdown the source offset of the first element shown, which lines the editor up exactly. */
export type SyncPosition = { fraction: number; offset?: number }

/** Keeps a preview's scroll in step with the editor beside it. `report` hears where the person
 * scrolled the preview to, and the preview scrolls to `request` each time its nonce changes. */
export type PreviewSync = {
  report: (position: SyncPosition) => void
  request: { position: SyncPosition; nonce: number } | null
}
