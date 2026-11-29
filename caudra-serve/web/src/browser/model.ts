import type { Project } from "@/projects/api"
import type { BrowserStatus, InstallProgress } from "@/browser/schema"
import { within } from "@/lib/paths"

export const INCOGNITO = "Incognito"
const BLOCKED_COUNT_CAP = 999

const INSTALLING = new Set<InstallProgress["state"]>(["resolving", "downloading", "unpacking"])

export function selectedProject(
  projects: Project[] | null,
  session: string | null,
  cwd: string | null
) {
  const contains = (root: string) => cwd !== null && within(root, cwd)
  return (
    projects?.find(
      (project) =>
        session &&
        [project.sessions, ...(project.worktrees?.map((tree) => tree.sessions) ?? [])].some(
          (sessions) => sessions.some((item) => item.id === session)
        )
    ) ??
    projects
      ?.filter(
        (project) =>
          contains(project.root) || project.worktrees?.some((tree) => contains(tree.root))
      )
      .sort((a, b) => b.root.length - a.root.length)[0] ??
    null
  )
}

/** The toolbar's short count of the requests the filter lists blocked on the shown page. */
export function blockedLabel(blocked: number) {
  return `${blocked > BLOCKED_COUNT_CAP ? `${BLOCKED_COUNT_CAP}+` : blocked} blocked`
}

export function installing(progress: InstallProgress) {
  return INSTALLING.has(progress.state)
}

/** Whether a viewer may start the browser: one is installed and its sandbox does not refuse. */
export function startable(status: BrowserStatus | null) {
  return !!status?.executable && !status.refused
}

