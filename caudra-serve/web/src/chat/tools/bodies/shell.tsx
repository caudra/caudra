import { useContext, useState } from "react"

import { CountDetails } from "#web/chat/count-details"
import type { CountFact } from "@/chat/count-facts"
import { byteSize, Caption, ExitInHeader, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { exitLabel } from "@/chat/tools/model"
import { Button } from "#web/components/ui/button"

type Shell = OutputOf<"Shell">

/** How a shell call run in the session's own directory names it. */
const SESSION_WORKDIR = "."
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
export function filteredLine(filter: NonNullable<Shell["filter"]>): string {
  const saved = filter.unfiltered_utf8_bytes === 0 ? 0 : Math.floor(PERCENT * (1 - filter.filtered_utf8_bytes / filter.unfiltered_utf8_bytes))
  return `Filtered · ${saved}% smaller`
}

/** The exact sizes behind a reduced output, and the filters that reduced it. */
export function reductionFacts(filter: NonNullable<Shell["filter"]>): CountFact[] {
  return [
    { label: REDUCTION_LABELS.printed, value: filter.unfiltered_utf8_bytes.toLocaleString() },
    { label: REDUCTION_LABELS.read, value: filter.filtered_utf8_bytes.toLocaleString() },
    ...(filter.stages.length > 0 ? [{ label: REDUCTION_LABELS.filters, value: filter.stages.join(", ") }] : []),
  ]
}

/** A command's result: where it ran when that is not the session's directory,
 * how it exited, and what it printed, stdout and stderr apart. Output the
 * server filtered for the model shows as the model read it, with the raw
 * capture a click away. The header already says how long it took. */
export function ShellBody({ value }: BodyProps<Shell>) {
  const [raw, setRaw] = useState(false)
  const filtered = value.filter !== null && !raw
  const exit = useContext(ExitInHeader) ? null : exitLabel({ Shell: value })
  const workdir = value.relative_workdir !== "" && value.relative_workdir !== SESSION_WORKDIR ? value.relative_workdir : null
  const cuts = [
    cutLine("stdout", value.stdout, value.stdout_utf8_bytes, value.stdout_preview_truncated || value.stdout_capture_truncated),
    cutLine("stderr", value.stderr, value.stderr_utf8_bytes, value.stderr_preview_truncated || value.stderr_capture_truncated),
  ].filter((line) => line !== null)
  return (
    <>
      {(workdir || exit) && (
        <p className="flex flex-wrap items-center gap-2 text-muted-foreground">
          {workdir && <span className="font-mono">{workdir}</span>}
          {exit && <span className="tool-exit">{exit}</span>}
        </p>
      )}
      {value.filter && (
        <p className="tool-economy" data-testid="shell-filtered">
          <CountDetails title={OUTPUT_REDUCTION} facts={reductionFacts(value.filter)} testId="shell-reduction">
            {filteredLine(value.filter)}
          </CountDetails>
          ·
          <Button type="button" variant="link" size="xs" className="h-auto px-0 pointer-coarse:min-h-11" onClick={() => setRaw(!raw)}>
            {raw ? SHOW_FILTERED : SHOW_RAW}
          </Button>
        </p>
      )}
      {filtered ? (
        <Text text={value.model_text} />
      ) : (
        <>
          {value.stdout && <Text text={value.stdout} />}
          {value.stderr && (
            <section className="tool-stderr" aria-label={STDERR}>
              <Caption>{STDERR}</Caption>
              <Text text={value.stderr} />
            </section>
          )}
        </>
      )}
      {cuts.map((line) => (
        <p key={line} className="tool-caption">
          {line}
        </p>
      ))}
      {value.output_limit_exceeded && <p className="tool-caption">{OUTPUT_LIMIT}</p>}
    </>
  )
}
