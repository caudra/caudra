import type { ReactNode } from "react"

import { Sticky } from "#web/components/surfaces/sticky"
import { Badge } from "#web/components/ui/badge"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { costText, intervalText, metricText, numberText, RateCell, SessionLink } from "#web/usage/efficiency-parts"
import { formatTime } from "@/devices/text"
import { capabilityTable, distributions, METRICS, sizeBucket, strataTable, type Group, type HasCapability, type Metric, type Summary } from "@/efficiency/model"
import type { Capability } from "@/efficiency/api"
import {
  API_PRICES, BY_CAPABILITY, BY_CAPABILITY_NOTE, BY_TYPE_AND_SIZE, CAPABILITY, CAPABILITY_LABELS, MEASURED_CAPABILITY, UNKNOWN, CORRECTIONS, COST_PER_SUCCESS, COST_PER_TASK, DISTRIBUTIONS, FIRST_TRY, groupLabel, INTERVAL, MEDIAN, METRIC, METRIC_LABELS,
  OUTCOME_LABELS, P90, reasoningEstimated, reasoningUnknown, RECENT_TASKS, SIZE_LABELS, SUCCESS, succeededSplit, TASKS, TYPE, TYPE_LABELS, UNCERTAIN, UNCERTAIN_DETAIL, unpricedTasks,
} from "@/efficiency/text"
import type { FleetTask } from "@/headless/use-efficiency"
import { formatCount, formatShare } from "@/usage/format"
import { NODE } from "@/usage/text"

const RECENT_LIMIT = 20
const CELL = "py-0.5 pr-3"

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return <div className="flex flex-col"><dt className="text-xs text-muted-foreground">{label}</dt><dd className="tabular-nums">{children}</dd></div>
}

const outcomeOf = (task: FleetTask) => task.outcome === "abandoned" ? OUTCOME_LABELS.abandoned : task.confirmed ? OUTCOME_LABELS.confirmed : OUTCOME_LABELS.silent

function Section({ title, children }: { title: string; children: ReactNode }) {
  return <section aria-label={title} className="space-y-2">
    <Sticky className="-mx-4 -mt-1 mb-0.75 px-4 py-1"><h3 className="text-sm font-semibold">{title}</h3></Sticky>
    <div role="region" aria-label={`${title} data`} tabIndex={0} className="max-w-full overflow-x-auto">{children}</div>
  </section>
}

/** One model and effort: its outcomes, per-task distributions, mix of work, and latest tasks. */
export function EfficiencyDetail({ group, summary, aggregate, capabilities, close }: {
  group: Group<FleetTask>; summary: Summary; aggregate: boolean; capabilities: { has: HasCapability; measured: Capability[] }; close: () => void
}) {
  const spread = distributions(group.tasks)
  const strata = strataTable(group.tasks)
  const needed = capabilityTable(group.tasks, capabilities.has)
  const recent = group.tasks.toSorted((a, b) => b.closed_at_ms - a.closed_at_ms).slice(0, RECENT_LIMIT)
  return <Sheet open onOpenChange={(open) => { if (!open) close() }}>
    <SheetContent className="sm:max-w-2xl">
      <SheetHeader>
        <SheetTitle className="break-all">{groupLabel(group)}</SheetTitle>
        <SheetDescription>{formatCount(summary.n)} {TASKS.toLowerCase()}{summary.subscription && `. ${API_PRICES}`}</SheetDescription>
      </SheetHeader>
      <SheetBody className="flex min-h-0 flex-1 flex-col gap-6 overflow-y-auto">
        <dl className="grid grid-cols-2 gap-3 text-sm sm:grid-cols-3">
          <Fact label={SUCCESS}><RateCell rate={summary.success} /><span className="block text-xs text-muted-foreground">{succeededSplit(summary.confirmed, summary.succeeded - summary.confirmed)}</span></Fact>
          <Fact label={FIRST_TRY}><RateCell rate={summary.firstTry} /></Fact>
          <Fact label={CORRECTIONS}>{numberText(summary.correctionsPerTask)}</Fact>
          <Fact label={COST_PER_TASK}>{costText(summary.cost.perTask)}</Fact>
          <Fact label={COST_PER_SUCCESS}>{costText(summary.cost.perSucceeded)}</Fact>
        </dl>
        {summary.unpriced > 0 && <p className="text-xs text-muted-foreground">{unpricedTasks(summary.unpriced)}</p>}
        <Section title={DISTRIBUTIONS}>
          <table aria-label={DISTRIBUTIONS} className="w-full text-sm tabular-nums">
            <thead className="text-xs text-muted-foreground"><tr>
              <th scope="col" className={`${CELL} text-left font-normal`}>{METRIC}</th>
              {[MEDIAN, INTERVAL, P90].map((label) => <th key={label} scope="col" className={`${CELL} text-right font-normal`}>{label}</th>)}
            </tr></thead>
            <tbody>{(Object.keys(METRICS) as Metric[]).map((metric) => {
              const shown = spread[metric]
              const format = metricText(metric)
              return <tr key={metric}>
                <th scope="row" className={`${CELL} text-left font-normal`}>{METRIC_LABELS[metric]}</th>
                <td className={`${CELL} text-right`}>{shown ? format(shown.median) : "—"}</td>
                <td className={`${CELL} text-right text-muted-foreground`}>{shown ? intervalText(shown.interval, format) : "—"}</td>
                <td className={`${CELL} text-right`}>{shown ? format(shown.p90) : "—"}</td>
              </tr>
            })}</tbody>
          </table>
          {summary.reasoningEstimated > 0 && <p className="text-xs text-muted-foreground">{reasoningEstimated(summary.reasoningEstimated)}</p>}
          {summary.reasoningUnknown > 0 && <p className="text-xs text-muted-foreground">{reasoningUnknown(summary.reasoningUnknown)}</p>}
        </Section>
        {strata.length > 0 && <Section title={BY_TYPE_AND_SIZE}>
          <table aria-label={BY_TYPE_AND_SIZE} className="w-full text-sm tabular-nums">
            <thead className="text-xs text-muted-foreground"><tr>
              <th scope="col" className={`${CELL} text-left font-normal`}>{TYPE}</th>
              {strata[0]!.cells.map(({ bucket }) => <th key={bucket} scope="col" className={`${CELL} text-right font-normal`}>{SIZE_LABELS[bucket]}</th>)}
            </tr></thead>
            <tbody>{strata.map(({ type, cells }) => <tr key={type}>
              <th scope="row" className={`${CELL} text-left font-normal`}>{TYPE_LABELS[type]}</th>
              {cells.map(({ bucket, n, success }) => <td key={bucket} className={`${CELL} text-right`}>{n ? `${formatCount(n)} · ${formatShare(success)}` : "—"}</td>)}
            </tr>)}</tbody>
          </table>
        </Section>}
        <Section title={BY_CAPABILITY}>
          <table aria-label={BY_CAPABILITY} className="w-full text-sm tabular-nums">
            <thead className="text-xs text-muted-foreground"><tr>
              <th scope="col" className={`${CELL} text-left font-normal`}>{CAPABILITY}</th>
              {[TASKS, SUCCESS, COST_PER_SUCCESS, UNKNOWN].map((label) => <th key={label} scope="col" className={`${CELL} text-right font-normal`}>{label}</th>)}
            </tr></thead>
            <tbody>{needed.map(({ capability, n, unknown, success, costPerSucceeded }) => <tr key={capability}>
              <th scope="row" className={`${CELL} text-left font-normal`}>{CAPABILITY_LABELS[capability]}</th>
              <td className={`${CELL} text-right`}>{formatCount(n)}</td>
              <td className={`${CELL} text-right`}><RateCell rate={success} /></td>
              <td className={`${CELL} text-right`}>{costText(costPerSucceeded)}</td>
              <td className={`${CELL} text-right text-muted-foreground`}>{formatCount(unknown)}</td>
            </tr>)}</tbody>
          </table>
          <div className="flex flex-col gap-1 pt-1 text-xs text-muted-foreground">
            <p>{BY_CAPABILITY_NOTE}</p>
            {capabilities.measured.map((capability) => <p key={capability}>{MEASURED_CAPABILITY[capability]}</p>)}
          </div>
        </Section>
        <Section title={RECENT_TASKS}>
          <table aria-label={RECENT_TASKS} className="w-full text-sm">
            <tbody>{recent.map((task) => <tr key={`${task.node} ${task.id}`} className="border-b align-top last:border-0">
              <td className={`${CELL} whitespace-nowrap text-muted-foreground`}>{formatTime(task.closed_at_ms)}</td>
              <td className={CELL}>
                {outcomeOf(task)}
                {task.uncertain && <Badge variant="outline" className="ml-1.5" title={UNCERTAIN_DETAIL}>{UNCERTAIN}</Badge>}
                <span className="block text-xs text-muted-foreground">
                  {[task.task_type && TYPE_LABELS[task.task_type], task.size !== null && SIZE_LABELS[sizeBucket(task.size)!], aggregate && `${NODE}: ${task.nodeLabel}`].filter(Boolean).join(" · ")}
                </span>
              </td>
              <td className={`${CELL} text-right tabular-nums`}>{costText(task.unpriced ? null : task.cost)}</td>
              <td className={CELL}><SessionLink id={task.session_id} /></td>
            </tr>)}</tbody>
          </table>
        </Section>
      </SheetBody>
    </SheetContent>
  </Sheet>
}
