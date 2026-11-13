import { useId } from "react"

import type { BinarySideInfo } from "./source"

export const BINARY_CHANGED = "Binary file changed. A text diff is not available."
export const UNKNOWN_SIZE = "unknown size"
const SHORT_HASH = 8
const BYTE_UNITS = [["megabyte", 1024 ** 2], ["kilobyte", 1024], ["byte", 1]] as const
const STATUS_COLORS = { Added: "text-(--git-added)", Deleted: "text-destructive", Modified: "text-muted-foreground" }

export type BinaryStatus = keyof typeof STATUS_COLORS

/** `bytes` in the largest unit it fills, signed when `signed` and not zero. */
export function formatBytes(bytes: number, signed = false): string {
  const [unit, size] = BYTE_UNITS.find(([, size]) => Math.abs(bytes) >= size) ?? BYTE_UNITS[2]
  return new Intl.NumberFormat(undefined, {
    style: "unit", unit, unitDisplay: unit === "byte" ? "long" : "short", maximumFractionDigits: unit === "byte" ? 0 : 1,
    signDisplay: signed ? "exceptZero" : "auto",
  }).format(bytes / size)
}

export function binaryStatus(old: BinarySideInfo | null, next: BinarySideInfo | null): BinaryStatus {
  return !old ? "Added" : !next ? "Deleted" : "Modified"
}

/** Both sides' values, once when they match, and the one there when a side is absent. */
function pair(old: string | undefined, next: string | undefined): string {
  return old !== undefined && next !== undefined && old !== next ? `${old} → ${next}` : old ?? next ?? ""
}

const contentType = (side: BinarySideInfo | null) => side?.kind.split(";")[0].trim()
const size = (side: BinarySideInfo | null) => side ? side.size === null ? UNKNOWN_SIZE : formatBytes(side.size) : undefined

/** A binary file's change in a line: added, deleted or modified, its size and
 * how it moved, its type, and a short hash of each side. */
export function BinarySummary({ old, next }: { old: BinarySideInfo | null; next: BinarySideInfo | null }) {
  const description = useId()
  const status = binaryStatus(old, next)
  const delta = old?.size != null && next?.size != null && old.size !== next.size ? formatBytes(next.size - old.size, true) : null
  const hash = pair(old?.hash?.slice(0, SHORT_HASH), next?.hash?.slice(0, SHORT_HASH))
  return <div role="group" aria-label="Binary file" aria-describedby={description} className="flex flex-wrap items-baseline gap-x-4 gap-y-1 px-3 py-2 text-xs">
    <span id={description} className="sr-only">{BINARY_CHANGED}</span>
    <span className={`font-semibold ${STATUS_COLORS[status]}`}>{status}</span>
    <dl className="contents">
      <div><dt className="inline text-muted-foreground">Size </dt><dd className="inline tabular-nums">{pair(size(old), size(next))}{delta && <span className="text-muted-foreground"> ({delta})</span>}</dd></div>
      <div><dt className="inline text-muted-foreground">Type </dt><dd className="inline">{pair(contentType(old), contentType(next))}</dd></div>
      {hash && <div><dt className="inline text-muted-foreground">Hash </dt><dd className="inline font-mono">{hash}</dd></div>}
    </dl>
  </div>
}
