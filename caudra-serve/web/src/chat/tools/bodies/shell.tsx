import { useContext, useState } from "react"

import { CountDetails } from "#web/chat/count-details"
import { Caption, ExitInHeader, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { exitLabel } from "@/chat/tools/model"
import { cutLine, filteredLine, OUTPUT_LIMIT, OUTPUT_REDUCTION, reductionFacts, SESSION_WORKDIR, SHOW_FILTERED, SHOW_RAW, STDERR } from "@/chat/tools/shell"
import { Button } from "#web/components/ui/button"

type Shell = OutputOf<"Shell">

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
        <Text text={value.model_text} numbered />
      ) : (
        <>
          {value.stdout && <Text text={value.stdout} numbered />}
          {value.stderr && (
            <section className="tool-stderr" aria-label={STDERR}>
              <Caption>{STDERR}</Caption>
              <Text text={value.stderr} numbered />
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
