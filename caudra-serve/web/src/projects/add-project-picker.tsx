import { useContext, type ReactNode } from "react"

import { FolderPicker } from "#web/projects/folder-picker"
import { ADD } from "#web/projects/folder-words"
import type { NodeId } from "@/lib/node"
import { projectGroup, worktreeGroup, type SessionGroup } from "@/projects/api"
import { ADDING, projectsOf, refusalRow, StoreContext, useApp } from "@/store"

export const ADD_PROJECT = "Add project"

export function AddProjectPicker({ node, close, selected, extra, keepLayout }: {
  node: NodeId
  close: () => void
  selected?: (path: string, listed?: SessionGroup) => void
  keepLayout?: boolean
  extra?: (shown: string | null) => ReactNode
}) {
  const store = useContext(StoreContext)!
  const projects = useApp(state => projectsOf(state, node))
  const listed = new Map((projects ?? []).flatMap(project => [
    ...(project.worktrees ?? []).map(tree => [tree.root, worktreeGroup(tree)] as const),
    [project.root, projectGroup(project)] as const,
  ]))
  return <FolderPicker node={node} title={ADD_PROJECT} action={ADD} offerGit close={close} extra={extra}
    isListed={path => listed.has(path)}
    pick={async (path, git) => {
      const group = listed.get(path)
      if (!group && !(await store.getState().addProject(path, node, { git, keepLayout }))) {
        const row = refusalRow(ADDING, node)
        const reason = store.getState().refusals[row] ?? "Could not add the folder."
        store.getState().dismissRefusal(row)
        return reason
      }
      selected?.(path, group)
      return null
    }}
  />
}
