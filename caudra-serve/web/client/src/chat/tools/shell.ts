import type { CountFact } from "@/chat/count-facts"
import { byteSize, type OutputOf } from "@/chat/tools/output"

type Filter = NonNullable<OutputOf<"Shell">["filter"]>

/** How a shell call run in the session's own directory names it. */
export const SESSION_WORKDIR = "."
export const STDERR = "stderr"
export const SHOW_RAW = "Show raw"
export const SHOW_FILTERED = "Show filtered"
const PERCENT = 100
export const OUTPUT_LIMIT = "Stopped after printing more than the output limit."
const UTF8 = new TextEncoder()

/** What says a stream was cut, and how much of it is shown, when it was. The
 * server keeps only the end of a stream, so nothing more can be read. */
export function cutLine(stream: string, text: string, printed: number, cut: boolean): string | null {
  return cut ? `${stream} cut · showing the last ${byteSize(UTF8.encode(text).length)} of ${byteSize(printed)}` : null
}

export const OUTPUT_REDUCTION = "Command output, in bytes. Billed tokens are under the turn."
export const REDUCTION_LABELS = { printed: "Printed", read: "Model read", filters: "Filters" }

/** What the token economy says of a reduced output: that it was filtered, and
 * how much smaller it got, rounded down so only an emptied output reads 100%. */
export function filteredLine(filter: Filter): string {
  const saved = filter.unfiltered_utf8_bytes === 0 ? 0 : Math.floor(PERCENT * (1 - filter.filtered_utf8_bytes / filter.unfiltered_utf8_bytes))
  return `Filtered · ${saved}% smaller`
}

/** The exact sizes behind a reduced output, and the filters that reduced it. */
export function reductionFacts(filter: Filter): CountFact[] {
  return [
    { label: REDUCTION_LABELS.printed, value: filter.unfiltered_utf8_bytes.toLocaleString() },
    { label: REDUCTION_LABELS.read, value: filter.filtered_utf8_bytes.toLocaleString() },
    ...(filter.stages.length > 0 ? [{ label: REDUCTION_LABELS.filters, value: filter.stages.join(", ") }] : []),
  ]
}
