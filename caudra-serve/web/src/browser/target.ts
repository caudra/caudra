import type { Project } from "@/projects/api"

export const UNTITLED = "Untitled session"

export function attachmentsWaiting(count: number): string {
  return `${count} attachment${count === 1 ? "" : "s"} waiting`
}

export interface TargetSession {
  id: string
  title: string
}

/** The sessions working in `project`, its worktrees' included, most recent
 * first after the open session, which leads whether the list holds it yet
 * or not, so a menu that shows only the first few always offers it. */
export function projectSessions(project: Project | undefined, open: TargetSession | null): TargetSession[] {
  const listed = project
    ? [...project.sessions, ...(project.worktrees ?? []).flatMap((tree) => tree.sessions)]
        .sort((a, b) => b.updated_at - a.updated_at)
        .map(({ id, title }) => ({ id, title: title || UNTITLED }))
    : []
  const leading = listed.find((session) => session.id === open?.id) ?? open
  return leading === null ? listed : [leading, ...listed.filter((session) => session !== leading)]
}

/** Where a browser tab adds what it grabs: the session chosen for it, else
 * the open one, else the project's most recent, as long as each works in
 * the tab's project. */
export function resolveTarget({
  chosen,
  routed,
  sessions,
}: {
  chosen: string | undefined
  routed: string | null
  sessions: TargetSession[]
}): TargetSession | null {
  const find = (id: string | null | undefined) => sessions.find((session) => session.id === id)
  return find(chosen) ?? find(routed) ?? sessions[0] ?? null
}
