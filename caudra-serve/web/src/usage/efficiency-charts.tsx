import type { ReactNode } from "react"
import { Bar, BarChart, CartesianGrid, ComposedChart, Line, Scatter, XAxis, YAxis } from "recharts"

import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { ChartContainer, ChartTooltip, ChartTooltipContent, type ChartConfig } from "#web/components/ui/chart"
import { costText, numberText } from "#web/usage/efficiency-parts"
import { keyColors, Swatch } from "#web/usage/parts"
import { paretoFront, TOKEN_PARTS, tokensPerTask, type Group, type Summary, type TokenPart } from "@/efficiency/model"
import { COST_PER_SUCCESS, groupLabel, SUCCESS, SUCCESS_VS_COST, SUCCESS_VS_COST_NOTE, TOKEN_LABELS, TOKENS_PER_TASK, TOKENS_PER_TASK_NOTE } from "@/efficiency/text"
import { formatShare } from "@/usage/format"

const FRONT_COLOR = "var(--muted-foreground)"
const FRONT_DASH = "4 4"
const STACK = "tokens"
const BAR_ROW_PX = 32
const BAR_AXIS_PX = 40
const LABEL_WIDTH = 160
const SHARE_DOMAIN: [number, number] = [0, 1]
const TOKEN_COLORS = Object.fromEntries(TOKEN_PARTS.map((part, i) => [part, `var(--usage-${i + 1})`])) as Record<TokenPart, string>
const TOKEN_CONFIG: ChartConfig = Object.fromEntries(TOKEN_PARTS.map((part) => [part, { label: TOKEN_LABELS[part], color: TOKEN_COLORS[part] }]))

interface Compared { group: Group; summary: Summary }

function ChartCard({ title, note, children }: { title: string; note: string; children: ReactNode }) {
  return <Card size="sm" className="min-w-0">
    <CardHeader><CardTitle>{title}</CardTitle><CardDescription>{note}</CardDescription></CardHeader>
    <CardContent className="flex flex-col gap-2">{children}</CardContent>
  </Card>
}

/** Success against cost per success for each model and effort, with the line of those no other beats on both, and
 * the average tokens a task took on each. */
export function EfficiencyCharts({ compared }: { compared: readonly Compared[] }) {
  const colors = keyColors("model", compared.map(({ group }) => groupLabel(group)))
  const points = compared.flatMap(({ group, summary }) => summary.success && summary.cost.perSucceeded !== null
    ? [{ label: groupLabel(group), success: summary.success.value, cost: summary.cost.perSucceeded }]
    : [])
  const front = paretoFront(points)
  const tokens = compared.map(({ group }) => ({ label: groupLabel(group), ...tokensPerTask(group.tasks) }))
  return <div className="grid gap-4 lg:grid-cols-2">
    <ChartCard title={SUCCESS_VS_COST} note={SUCCESS_VS_COST_NOTE}>
      <ChartContainer config={{}} role="img" aria-label={SUCCESS_VS_COST} className="aspect-auto h-56 w-full">
        <ComposedChart data={front} margin={{ top: 8, right: 12, bottom: 4, left: 0 }}>
          <CartesianGrid />
          <XAxis type="number" dataKey="cost" name={COST_PER_SUCCESS} tickFormatter={costText} />
          <YAxis type="number" dataKey="success" name={SUCCESS} domain={SHARE_DOMAIN} tickFormatter={formatShare} width={40} />
          <ChartTooltip content={<ChartTooltipContent />} />
          <Line dataKey="success" stroke={FRONT_COLOR} strokeDasharray={FRONT_DASH} dot={false} isAnimationActive={false} legendType="none" tooltipType="none" />
          {points.map((point) => <Scatter key={point.label} name={point.label} data={[point]} dataKey="success" fill={colors.get(point.label)} isAnimationActive={false} />)}
        </ComposedChart>
      </ChartContainer>
      <ul aria-label={`${SUCCESS_VS_COST} legend`} className="flex flex-col gap-1 text-xs">
        {points.map((point) => <li key={point.label} className="flex items-center gap-2">
          <Swatch color={colors.get(point.label)!} />
          <span className="min-w-0 flex-1 truncate">{point.label}</span>
          <span className="tabular-nums text-muted-foreground">{formatShare(point.success)} · {costText(point.cost)}</span>
        </li>)}
      </ul>
    </ChartCard>
    <ChartCard title={TOKENS_PER_TASK} note={TOKENS_PER_TASK_NOTE}>
      <ChartContainer config={TOKEN_CONFIG} role="img" aria-label={TOKENS_PER_TASK} className="aspect-auto w-full" style={{ height: tokens.length * BAR_ROW_PX + BAR_AXIS_PX }}>
        <BarChart data={tokens} layout="vertical" margin={{ top: 4, right: 12, bottom: 4, left: 0 }}>
          <CartesianGrid horizontal={false} />
          <XAxis type="number" tickFormatter={numberText} />
          <YAxis type="category" dataKey="label" width={LABEL_WIDTH} />
          <ChartTooltip content={<ChartTooltipContent />} />
          {TOKEN_PARTS.map((part) => <Bar key={part} dataKey={part} name={TOKEN_LABELS[part]} stackId={STACK} fill={`var(--color-${part})`} isAnimationActive={false} />)}
        </BarChart>
      </ChartContainer>
      <ul aria-label={`${TOKENS_PER_TASK} legend`} className="flex flex-wrap gap-x-3 gap-y-1 text-xs">
        {TOKEN_PARTS.map((part) => <li key={part} className="flex items-center gap-1.5"><Swatch color={TOKEN_COLORS[part]} />{TOKEN_LABELS[part]}</li>)}
      </ul>
    </ChartCard>
  </div>
}
