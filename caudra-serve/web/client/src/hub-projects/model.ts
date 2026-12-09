import type { HubProject, HubProjectsReply, ProjectFolder } from "@/hub-projects/api"
import { THIS_HUB } from "@/hub-projects/text"
import { shortNodeId } from "@/lib/node"

const SHORT_PROJECT_ID = 6

/** The end of a project's id, its random part, enough to tell two of the same name apart. */
export const shortProjectId = (id: string) => `…${id.slice(-SHORT_PROJECT_ID)}`

/** What a folder's machine is called: this hub, or the node by its label. */
export const machineName = (folder: Pick<ProjectFolder, "node" | "label">) => (folder.node === null ? THIS_HUB : (folder.label ?? shortNodeId(folder.node)))

export interface Machine {
  node: string | null
  name: string
  folders: ProjectFolder[]
}

/** `folders` by machine, this hub first, then the nodes by name, each machine's folders by path. */
export function foldersByMachine(folders: ProjectFolder[]): Machine[] {
  const machines = new Map<string | null, Machine>()
  for (const folder of folders) {
    const machine = machines.get(folder.node) ?? { node: folder.node, name: machineName(folder), folders: [] }
    machine.folders.push(folder)
    machines.set(folder.node, machine)
  }
  for (const machine of machines.values()) machine.folders.sort((left, right) => left.path.localeCompare(right.path))
  return [...machines.values()].sort((left, right) => Number(left.node !== null) - Number(right.node !== null) || left.name.localeCompare(right.name))
}

/** The bound folders whose history no longer matches their project's, with the project each is bound to. */
export function staleFolders(reply: HubProjectsReply): { folder: ProjectFolder; project: HubProject }[] {
  return reply.projects.flatMap((project) => project.folders.filter((folder) => folder.state === "stale").map((folder) => ({ folder, project })))
}

/** Every project but `id`, by name, which a folder may bind to or a project merge into. */
export const otherProjects = (reply: HubProjectsReply, id: string | null) =>
  reply.projects.filter((project) => project.id !== id).sort((left, right) => left.name.localeCompare(right.name))

/** Whom a folder belongs to on the page: its machine and its id there. */
export const folderKey = (folder: Pick<ProjectFolder, "node" | "local_id">) => `${folder.node ?? ""}/${folder.local_id}`
