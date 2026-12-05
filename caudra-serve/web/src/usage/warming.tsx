import { Badge } from "#web/components/ui/badge"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import { OUTCOMES, type Warming } from "@/usage/api"
import { formatCost, formatCount, formatShare } from "@/usage/format"
import { ESTIMATED, OUTCOME_LABELS, uncalibrated, WARMING, WARMING_COLUMNS, WARMING_DETAIL } from "@/usage/text"

/** Of the requests that came after the cache would have expired, the share that read it. A shadow never sees it. */
function postWarmHitRate({ kind, outcomes }: Warming): number | null {
  if (kind === "shadow") return null
  const hits = (outcomes.saved ?? 0) + (outcomes.marginal ?? 0)
  const asked = hits + (outcomes.missed ?? 0)
  return asked === 0 ? null : hits / asked
}

/** What warming sent and saved, and beside it what it would have done while it was off, as the terminal's `/usage`
 * shows it. Nothing while no episode was recorded. */
export function WarmingCard({ warming }: { warming: readonly Warming[] }) {
  if (warming.length === 0) return null
  const left = warming.reduce((sum, row) => sum + row.uncalibrated_cost, 0)
  return (
    <Card size="sm" data-testid="usage-warming">
      <CardHeader>
        <CardTitle>{WARMING}</CardTitle>
        <CardDescription>{WARMING_DETAIL}</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-2">
        <StackTable>
          <StackHead>
            <Th numeric={false}>{WARMING_COLUMNS.mode}</Th>
            <Th>{WARMING_COLUMNS.episodes}</Th>
            <Th>{WARMING_COLUMNS.warms}</Th>
            <Th>{WARMING_COLUMNS.cost}</Th>
            <Th>{WARMING_COLUMNS.saved}</Th>
            <Th>{WARMING_COLUMNS.net}</Th>
            <Th>{WARMING_COLUMNS.hit}</Th>
          </StackHead>
          <StackBody>
            {warming.map((row) => (
              <StackRow key={`${row.kind} ${row.mode}`}>
                <Td lead label={WARMING_COLUMNS.mode}>
                  <span className="flex flex-col gap-1">
                    <span>{row.mode}{row.kind === "shadow" && <span className="text-muted-foreground"> ({ESTIMATED})</span>}</span>
                    <span className="flex flex-wrap gap-1">
                      {OUTCOMES.filter((outcome) => (row.outcomes[outcome] ?? 0) > 0).map((outcome) => (
                        <Badge key={outcome} variant="secondary" title={OUTCOME_LABELS[outcome]!.detail}>
                          {OUTCOME_LABELS[outcome]!.label} {formatCount(row.outcomes[outcome]!)}
                        </Badge>
                      ))}
                    </span>
                  </span>
                </Td>
                <Td label={WARMING_COLUMNS.episodes}>{formatCount(row.episodes)}</Td>
                <Td label={WARMING_COLUMNS.warms}>{formatCount(row.warms)}</Td>
                <Td label={WARMING_COLUMNS.cost}>{formatCost(row.warm_cost)}</Td>
                <Td label={WARMING_COLUMNS.saved}>{formatCost(row.saved_cost)}</Td>
                <Td label={WARMING_COLUMNS.net}>{formatCost(row.saved_cost - row.warm_cost)}</Td>
                <Td label={WARMING_COLUMNS.hit}>{formatShare(postWarmHitRate(row))}</Td>
              </StackRow>
            ))}
          </StackBody>
        </StackTable>
        {left > 0 && <p className="text-xs text-muted-foreground">{uncalibrated(formatCost(left))}</p>}
      </CardContent>
    </Card>
  )
}
