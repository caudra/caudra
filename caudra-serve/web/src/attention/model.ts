import type { Issue, Priority, ReviewKind } from "@/attention/issues"
import type { QuotaRisk } from "@/attention/quota"
import { SELF_NODE } from "@/lib/node"
import { loginEndText } from "@/provider-accounts/usage"
import { FLEET, HUB, WORKSPACE, type FLEET_PAGES } from "#web/fleet/navigation"

export const PRIORITIES: Priority[] = ["waiting", "failure", "risk"]
export const HEADINGS = { waiting: "Waiting for you", failure: "Needs fixing", risk: "At risk" }
export const NEEDS_YOU = "Needs you"
const REVIEWS: Record<ReviewKind, [string, string]> = {
  budget: ["spent budget", "spent budgets"],
  held: ["message held", "messages held"], commission: ["commission to approve", "commissions to approve"],
  commission_failed: ["failed commission", "failed commissions"], work_review: ["paused task", "paused tasks"],
}

type Destination = typeof FLEET_PAGES[number]["id"] | "settings" | "manage" | "inbox" | "provider-accounts" | `group:${string}` | `node:${string}` | `pool:${string}` | `account:${string}`
export type Summary = { total: number; priority: Priority; label: string }
export type Group = Summary & { id: string; items: Issue[] }
export const countText = (n: number) => n > 99 ? "99+" : String(n)
export const remaining = (risk: QuotaRisk) => `${risk.left > 0 && risk.left < 1 ? "<1" : Math.floor(risk.left)}% left`
const quotaText = (risk: QuotaRisk) => `${risk.stale ? "Last known: " : ""}${remaining(risk)}`

function hubPaths(provider: string, account: string): Destination[] {
  return [`group:${HUB}`, "providers", `pool:hub-page:${provider}`, `account:hub-page:${provider}:${account}`]
}

function machinePaths(node: string, provider: string, account: string): Destination[] {
  return [`group:${FLEET}`, "nodes", "provider-accounts", `node:${node}`, `node:${node}:providers`, `pool:${node}:${provider}`, `account:${node}:${provider}:${account}`]
}

function paths(issue: Issue): Destination[] {
  if (issue.kind === "session" && !issue.inbox) return []
  const paths: Destination[] = ["settings", "manage"]
  if (issue.kind === "app") return [...paths, `group:${WORKSPACE}`, "apps"]
  if (issue.kind === "login") {
    const { node, provider, account } = issue.login
    return [...paths, ...(node === SELF_NODE ? hubPaths(provider, account) : []), ...machinePaths(node, provider, account)]
  }
  if (issue.kind !== "quota") return [...paths, `group:${WORKSPACE}`, "inbox", "messaging"]
  const { provider, node, account, machines } = issue.risk
  if (node === null) paths.push(...hubPaths(provider, account))
  for (const machine of machines) paths.push(...machinePaths(machine.node, provider, machine.account))
  return paths
}

function groupId(issue: Issue) {
  switch (issue.kind) {
    case "quota": return `quota:${issue.risk.provider}`
    case "login": return `login:${issue.login.provider}:${issue.priority}`
    case "review": return issue.review
    default: return `${issue.kind}:${issue.priority}`
  }
}

export function groupLabel(issue: Issue, count: number): string {
  const plural = count !== 1
  switch (issue.kind) {
    case "quota": return `${issue.risk.providerName}${plural ? ` (${count})` : ""} · ${quotaText(issue.risk)}`
    case "login": return `${issue.login.providerName}${plural ? ` (${count})` : ""} · ${loginEndText(issue.login)}`
    case "review": return `${count} ${REVIEWS[issue.review][plural ? 1 : 0]}`
    case "session": return `${count} session${plural ? "s" : ""} ${issue.reason === "failed" ? "failed" : "waiting"}`
    case "app": return plural ? `${count} apps need attention` : `${issue.name} needs attention`
  }
}

function summary(items: Issue[]): Summary {
  const first = items[0]!
  const total = items.reduce((sum, item) => sum + item.count, 0)
  const account = items.find(item => item.kind === "quota" || item.kind === "login")
  const text = account && (account.kind === "quota" ? quotaText(account.risk) : loginEndText(account.login))
  const onlyHeld = first.kind === "review" && first.review === "held" && items.length === 1
  const label = text ? (total > 1 ? `${countText(total)} · ${text}` : text) : onlyHeld ? `${countText(total)} held` : countText(total)
  return { total, priority: first.priority, label }
}

export function attentionIndex(issues: Issue[]) {
  const items = [...new Map(issues.map(issue => [issue.key, issue])).values()].sort((a, b) => {
    if (a.kind === "quota" && b.kind === "quota") return a.risk.left - b.risk.left
    return PRIORITIES.indexOf(a.priority) - PRIORITIES.indexOf(b.priority)
  })
  const branches = new Map<Destination, Issue[]>()
  for (const issue of items) {
    for (const path of new Set(paths(issue))) {
      const branch = branches.get(path)
      if (branch) branch.push(issue)
      else branches.set(path, [issue])
    }
  }
  const marks = new Map<string, Summary>()
  for (const [path, branch] of branches) marks.set(path, summary(branch))
  const grouped = new Map<string, Issue[]>()
  for (const issue of items) {
    const id = groupId(issue)
    const group = grouped.get(id)
    if (group) group.push(issue)
    else grouped.set(id, [issue])
  }
  const groups = Array.from(grouped, ([id, items]): Group => {
    const stats = summary(items)
    return { ...stats, id, items, label: groupLabel(items[0]!, stats.total) }
  })
  return { groups, marks, total: items.reduce((sum, item) => sum + item.count, 0) }
}
