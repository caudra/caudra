import type { Project } from "@/projects/api"
import type { BrowserStatus, ClientMessage, InstallProgress, Tab } from "./schema"

const INSTALLING = new Set<InstallProgress["state"]>(["resolving", "downloading", "unpacking"])

const PASSIVE_MESSAGES = new Set<ClientMessage["type"]>([
  "ack",
  "attach",
  "switchTab",
  "resize",
  "ping",
  "newTab",
  "closeTab",
  "takeControl",
  "release"
])

export function selectedProject(
  projects: Project[] | null,
  session: string | null,
  cwd: string | null
) {
  const contains = (root: string) =>
    cwd === root || !!cwd?.startsWith(root.replace(/\/$/, "") + "/")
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

export function ownership(owner: Tab["owner"], message: ClientMessage): "allow" | "takeControl" {
  if (
    owner !== "agent" ||
    PASSIVE_MESSAGES.has(message.type) ||
    (message.type === "mouse" && message.event === "mouseMoved")
  )
    return "allow"
  return "takeControl"
}

export function installing(progress: InstallProgress) {
  return INSTALLING.has(progress.state)
}

/** Whether a viewer may start the browser: one is installed and its sandbox does not refuse. */
export function startable(status: BrowserStatus | null) {
  return !!status?.executable && !status.refused
}

export function selectTab(tabs: Tab[], preferred: string | null, active: string | null) {
  return (
    tabs.find((tab) => tab.id === preferred)?.id ??
    tabs.find((tab) => tab.id === active)?.id ??
    tabs[0]?.id ??
    null
  )
}
