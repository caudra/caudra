import { GitPullRequestIcon, PlugIcon, type LucideIcon } from "lucide-react"

const ICONS: Record<string, LucideIcon> = { github: GitPullRequestIcon }

export function integrationIcon(id: string): LucideIcon {
  return ICONS[id] ?? PlugIcon
}
