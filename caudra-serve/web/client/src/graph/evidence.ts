import type { Evidence } from "./schema"

export type EvidenceItem = Evidence["items"][number]
export type ClaimEvidence = Extract<EvidenceItem, { from: "claim" }>
type Record = { [key: string]: unknown }

const WEB_SCHEMES = new Set(["http:", "https:"])

/** `value` as text to show as is: a string itself, anything else as JSON. Never markup. */
export function plainText(value: unknown): string {
  return typeof value === "string" ? value : JSON.stringify(value) ?? ""
}

/** The string `record` holds at `key`, or null when it holds none. */
export function field(record: Record | null | undefined, key: string): string | null {
  const value = record?.[key]
  return typeof value === "string" && value !== "" ? value : null
}

/** The strings `record` holds in the list at `key`. */
export function fields(record: Record | null | undefined, key: string): string[] {
  const value = record?.[key]
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : []
}

/** `value` when it is an http or https address a link may open, else null. */
export function webAddress(value: unknown): string | null {
  if (typeof value !== "string") return null
  try {
    const url = new URL(value)
    return WEB_SCHEMES.has(url.protocol) ? url.href : null
  } catch {
    return null
  }
}

/** The quote a claim or an inline evidence entry cites: its selector's exact text, else its
 * `quote`, with the selector's prefix and suffix around it when given. */
export function quoteOf(record: Record): { prefix: string | null; exact: string; suffix: string | null; anchor: string | null } | null {
  const selector = record.selector
  const parts = selector !== null && typeof selector === "object" ? selector as Record : {}
  const exact = field(parts, "exact") ?? field(record, "quote")
  return exact === null ? null : { prefix: field(parts, "prefix"), exact, suffix: field(parts, "suffix"), anchor: field(parts, "anchor") }
}

/** A record's half-open valid interval, written `[from, to)`, or null when it has none. */
export function validInterval(record: Record): string | null {
  const from = field(record, "valid_from")
  const to = field(record, "valid_to")
  return from === null && to === null ? null : `[${from ?? "…"}, ${to ?? "open"})`
}

/** What a claim says: its object or value. */
export function claimValue(claim: Record): string {
  return field(claim, "object") ?? plainText(claim.value)
}

/** A confidence's labels joined, or null when the record carries none. */
export function confidenceOf(record: Record): string | null {
  const confidence = record.confidence
  if (confidence === null || typeof confidence !== "object") return null
  const parts = ["level", "basis", "assessor"].map(key => field(confidence as Record, key)).filter(part => part !== null)
  return parts.length ? parts.join(" · ") : null
}
