import type { Integrations, IssueDetail } from "@/integrations/schema"

export const ISSUE_REPOSITORY_REQUIRED = "Select a worktree with a repository on this connection's host to find issues."

export function issueConnections(catalog: Integrations) {
  return catalog.connections.filter(connection => catalog.integrations.some(descriptor => descriptor.id === connection.integration && descriptor.capabilities.issues))
}

export function issueText(issue: IssueDetail): string {
  return `${issue.key}: ${issue.title}\n${issue.url}\nState: ${issue.state}\nKind: ${issue.kind ?? "Issue"}\nAssignee: ${issue.assignee?.login ?? "Unassigned"}\n\n${issue.body}${issue.comments_list.map(comment => `\n\n${comment.author?.login ?? "Unknown author"} (${comment.created_at}):\n${comment.body}`).join("")}`
}
