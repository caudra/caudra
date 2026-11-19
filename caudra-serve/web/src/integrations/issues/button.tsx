import { Button } from "#web/components/ui/button"
import { useShell } from "#web/components/shell"
import { useIntegrations } from "../use-integrations"
import { issueConnections } from "@/integrations/connection"

export function IssuesButton() {
  const { data } = useIntegrations()
  const { openIssues } = useShell()
  return data && issueConnections(data).length > 0 ? <Button variant="ghost" className="w-full justify-start text-xs" onClick={openIssues}>Find an issue</Button> : null
}
