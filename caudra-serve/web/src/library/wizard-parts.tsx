import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { outcomeCounts, type RunResult } from "@/library/clashes"
import type { BulkRow } from "@/headless/use-library-bulk"
import type { ClashChoice } from "@/headless/use-library-import"
import { OUTCOME_LABELS } from "@/hub-provider-accounts/text"
import type { NodeOutcome } from "@/hub-provider-accounts/api"
import { ASSIGNMENTS, BULK_OUTCOMES, bulkSummary, CLASH_CHOICES, FILE_DELETED, RUN_OUTCOMES, RUN_WAIT, RUNNING, runSummary, type RunOutcome } from "@/library/text"

const CLASH_ORDER: readonly ClashChoice[] = ["skip", "replace", "rename"]
const RUN_TONES: Record<RunOutcome, PillTone> = { created: "ok", replaced: "ok", skipped: "muted", failed: "error" }
const REFUSED_OUTCOMES: ReadonlySet<string> = new Set(["refused", "conflict"])

/** Skip, Replace or Rename, for one clash or for every clash. Replace is off where nothing of the kind is replaced. */
export function ClashChoices({ value, onChange, replaceable, label, testId }: { value: ClashChoice; onChange: (choice: ClashChoice) => void; replaceable: boolean; label: string; testId: string }) {
  return (
    <ToggleGroup type="single" variant="outline" size="sm" spacing={0} value={value} onValueChange={(chosen) => { if (chosen) onChange(chosen as ClashChoice) }} aria-label={label} data-testid={testId}>
      {CLASH_ORDER.map((choice) => (
        <ToggleGroupItem key={choice} value={choice} disabled={choice === "replace" && !replaceable} className="px-3 text-muted-foreground data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11" data-testid={`${testId}-${choice}`}>
          {CLASH_CHOICES[choice]}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  )
}

/** The steps of a dialog, the current one marked. */
export function StepList<Step extends string>({ steps, current, labels }: { steps: readonly Step[]; current: Step; labels: Record<Step, string> }) {
  return (
    <ol className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
      {steps.map((step) => (
        <li key={step} aria-current={current === step ? "step" : undefined} className="aria-[current=step]:font-medium aria-[current=step]:text-foreground">{labels[step]}</li>
      ))}
    </ol>
  )
}

/** What each entry of a batch did as it settles, then those still running, with how many came out each way. */
export function RunResults({ results, entries, running, testId }: { results: readonly RunResult[]; entries: readonly { key: string; label: string }[]; running: boolean; testId: string }) {
  const label = (key: string) => entries.find((entry) => entry.key === key)?.label ?? key
  const waiting = running ? entries.filter((entry) => !results.some((result) => result.key === entry.key)) : []
  return (
    <>
      <p role="status" data-testid={`${testId}-summary`}>{runSummary(outcomeCounts(results))}</p>
      {running && <p className="text-muted-foreground" data-testid={`${testId}-wait`}>{RUN_WAIT}</p>}
      <ul className="flex flex-col divide-y">
        {results.map((result) => (
          <li key={result.key} className="flex flex-col gap-1 py-2" data-testid={`${testId}-result`} data-key={result.key} data-outcome={result.outcome}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-mono text-sm break-all">{label(result.key)}</span>
              <StatusPill size="sm" tone={RUN_TONES[result.outcome]} label={RUN_OUTCOMES[result.outcome]} />
            </div>
            {result.reason && <p className="text-xs text-muted-foreground">{result.reason}</p>}
          </li>
        ))}
        {waiting.map((entry) => (
          <li key={entry.key} className="flex flex-wrap items-center gap-2 py-2" data-testid={`${testId}-result`} data-key={entry.key} data-outcome="running">
            <span className="font-mono text-sm break-all">{entry.label}</span>
            <StatusPill size="sm" tone="muted" label={RUNNING} />
          </li>
        ))}
      </ul>
    </>
  )
}

/** What a bulk action did for each entry: done or why not, each holder that did not take it, and a deleted own file. */
export function BulkRows({ rows, label, testId, title }: { rows: readonly BulkRow[]; label: (holder: string) => string; testId: string; title?: boolean }) {
  return (
    <section className="flex flex-col gap-1" data-testid={testId}>
      {title && <h4 className="font-medium">{ASSIGNMENTS}</h4>}
      <p role="status" data-testid={`${testId}-summary`}>{bulkSummary(rows.filter((row) => row.ok).length, rows.filter((row) => !row.ok).length)}</p>
      <ul className="flex flex-col divide-y">
        {rows.map((row) => (
          <li key={row.id} className="flex flex-col gap-1 py-2" data-testid={`${testId}-row`} data-entry={row.id} data-ok={row.ok}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-mono text-sm break-all">{row.name}</span>
              <StatusPill size="sm" tone={row.ok ? "ok" : "error"} label={row.ok ? BULK_OUTCOMES.done : BULK_OUTCOMES.failed} />
            </div>
            {row.reason && <p className="text-xs text-muted-foreground">{row.reason}</p>}
            {row.fileDeleted && <p className="text-xs text-muted-foreground">{FILE_DELETED}</p>}
            {row.holders.filter((holder) => REFUSED_OUTCOMES.has(holder.outcome)).map((holder) => (
              <p key={holder.holder} className="text-xs text-muted-foreground">{`${label(holder.holder)}: ${OUTCOME_LABELS[holder.outcome as NodeOutcome["outcome"]] ?? holder.outcome}${holder.code ? ` (${holder.code})` : ""}`}</p>
            ))}
          </li>
        ))}
      </ul>
    </section>
  )
}
