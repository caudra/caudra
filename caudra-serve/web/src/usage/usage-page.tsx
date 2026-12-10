import { useRouter, useRouterState } from "@tanstack/react-router"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { PageHeader } from "#web/fleet/layout"
import { useNodeParam } from "#web/router"
import { UsageView } from "#web/usage/usage-view"
import { SpeedView } from "#web/usage/speed-view"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { USAGE, USAGE_DETAIL } from "@/usage/text"

function UsageViews({ only }: { only?: NodeId }) {
  const router = useRouter()
  const speed = useRouterState({ select: (state) => state.location.search.view === "speed" })
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <ToggleGroup type="single" variant="outline" size="sm" spacing={0} aria-label="Usage view" value={speed ? "speed" : "spend"} onValueChange={(value) => {
        if (value) void router.navigate({ to: ".", search: (previous) => ({ ...previous, view: value === "speed" ? "speed" : undefined }) })
      }}>
        <ToggleGroupItem value="spend" className="px-3 pointer-coarse:min-h-11">Spend</ToggleGroupItem>
        <ToggleGroupItem value="speed" className="px-3 pointer-coarse:min-h-11">Speed</ToggleGroupItem>
      </ToggleGroup>
      {speed ? <SpeedView only={only} /> : <UsageView only={only} />}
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
