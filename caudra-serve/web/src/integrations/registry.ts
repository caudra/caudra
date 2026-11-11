import { GitPullRequestIcon, PlugIcon, TicketIcon, type LucideIcon } from "lucide-react"

const ICONS: Record<string, LucideIcon> = { github: GitPullRequestIcon, jira: TicketIcon }
export const ISSUE_REPOSITORY_REQUIRED = "Select a worktree with a GitHub repository on this connection's host to find issues."

export function issueNeedsRepository(id: string): boolean {
  return id === "github"
}

export function integrationIcon(id: string): LucideIcon {
  return ICONS[id] ?? PlugIcon
}
