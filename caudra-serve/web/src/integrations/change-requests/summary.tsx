import { Badge } from "#web/components/ui/badge"
import type { ChangeRequest } from "@/integrations/schema"

export function RequestBadges({ request }: { request: ChangeRequest }) {
  return <>
    <Badge variant="secondary">{request.state}</Badge>
    {request.draft && <Badge variant="outline">Draft</Badge>}
    {request.checks && <Badge variant="outline">Checks: {request.checks}</Badge>}
    {request.review_decision && <Badge variant="outline">{request.review_decision.replaceAll("_", " ")}</Badge>}
  </>
}
