import { useRouter, useRouterState } from "@tanstack/react-router"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { PageHeader } from "#web/fleet/layout"
import { useNodeParam } from "#web/router"
import { EfficiencyView } from "#web/usage/efficiency-view"
import { UsageView } from "#web/usage/usage-view"
import { SpeedView } from "#web/usage/speed-view"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { DEFAULT_VIEW, validateUsageSearch, VIEWS, type View } from "@/usage/query"
import { USAGE, USAGE_DETAIL } from "@/usage/text"

const VIEW_LABELS: Record<View, string> = { spend: "Spend", speed: "Speed", efficiency: "Efficiency" }

function UsageViews({ only }: { only?: NodeId }) {
  const router = useRouter()
  const view = useRouterState({ select: (state) => validateUsageSearch(state.location.search).view ?? DEFAULT_VIEW })
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <ToggleGroup type="single" variant="outline" size="sm" spacing={0} aria-label="Usage view" value={view} onValueChange={(value) => {
        if (value) void router.navigate({ to: ".", search: (previous) => ({ ...previous, view: value === DEFAULT_VIEW ? undefined : value as View }) })
      }}>
        {VIEWS.map((shown) => <ToggleGroupItem key={shown} value={shown} className="px-3 pointer-coarse:min-h-11">{VIEW_LABELS[shown]}</ToggleGroupItem>)}
      </ToggleGroup>
      {view === "speed" ? <SpeedView only={only} /> : view === "efficiency" ? <EfficiencyView only={only} /> : <UsageView only={only} />}
    </div>
  )
}

export function UsagePage() {
  return (
    <>
      <PageHeader title={USAGE} topic="usage" description={USAGE_DETAIL} />
      <UsageViews />
    </>
  )
}

export function NodeUsagePage() {
  const parsed = nodeIdSchema.safeParse(useNodeParam())
  return parsed.success ? <UsageViews key={parsed.data} only={parsed.data} /> : null
}
