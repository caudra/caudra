import type { BinarySideName } from "#web/binary/source"

export const PDF_PAGES = "Pages side by side"
export const PDF_CHANGES = "Page changes"
/** What the gap beside a page on one side only says. */
export const GAP_LABELS: Record<BinarySideName, string> = { old: "Page added", new: "Page removed" }
