import { Button } from "@/components/ui/button"
import { useShell } from "@/components/shell"
import { useIntegrations } from "../use-integrations"
import { issueConnections } from "./model"

export function IssuesButton() {
  const { data } = useIntegrations()
  const { openIssues } = useShell()
  return data && issueConnections(data).length > 0 ? <Button variant="ghost" className="w-full justify-start text-xs" onClick={openIssues}>Find an issue</Button> : null
}
