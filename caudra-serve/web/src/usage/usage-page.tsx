import { PageHeader } from "#web/fleet/layout"
import { useNodeParam } from "#web/router"
import { UsageView } from "#web/usage/usage-view"
import { nodeIdSchema } from "@/lib/node"
import { USAGE, USAGE_DETAIL } from "@/usage/text"

/** Usage across this server and every node it manages. */
export function UsagePage() {
  return (
    <>
      <PageHeader title={USAGE} topic="usage" description={USAGE_DETAIL} />
      <UsageView />
    </>
  )
}

/** One machine's usage, under its node pages. */
export function NodeUsagePage() {
  const parsed = nodeIdSchema.safeParse(useNodeParam())
  return parsed.success ? <UsageView key={parsed.data} only={parsed.data} /> : null
}
