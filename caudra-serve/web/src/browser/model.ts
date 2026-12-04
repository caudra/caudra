import type { Project } from "@/projects/api"
import type { BrowserStatus, InstallProgress, ServerMessage } from "@/browser/schema"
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

type DownloadMessage = Extract<ServerMessage, { type: "download" }>
/** A download of the project, with where a finished one lies on the server. */
export type BrowserDownload = DownloadMessage["download"] & { path?: string }
const MAX_DOWNLOADS = 30

/** The downloads once `message` arrives, newest last, and whether it finished one the list showed
 * under way. A download the server deleted leaves the list. */
export function receivedDownload(items: BrowserDownload[], { download, path }: DownloadMessage) {
  const before = items.find((item) => item.guid === download.guid)
  const others = items.filter((item) => item.guid !== download.guid)
  return {
    items: download.state === "deleted" ? others : [...others, { ...download, path }].slice(-MAX_DOWNLOADS),
    finished: before?.state === "inProgress" && download.state === "completed",
  }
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

