import { FolderIcon, GitBranchIcon, MessageSquarePlusIcon, PlusIcon, Trash2Icon, XIcon } from "lucide-react"
import { useState, type FormEvent } from "react"
import { useShallow } from "zustand/react/shallow"

import { ServerText } from "@/components/server-text"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  SidebarGroup,
  SidebarGroupAction,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuAction,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
} from "@/components/ui/sidebar"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { REACH_TEXT } from "@/nodes/machine"
import { THIS_MACHINE } from "@/nodes/nodes-panel"
import { projectGroup, worktreeGroup, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { useLeaveSession } from "@/router"
import { Note } from "@/sessions/session-list"
import {
  ADDING,
  machineOf,
  machineReachable,
  nodeLabel,
  projectsOf,
  refusalRow,
  remoteMachines,
  useApp,
  type AppState,
} from "@/store"

export const PROJECTS_LABEL = "Projects"
export const NO_PROJECTS = "No projects yet."
export const ALL_PROJECTS = "All projects"
export const ADD_PROJECT = "Add project"
export const NEW_WORKTREE = "New worktree"
export const NEW_CHAT = "New chat"
export const REMOVE = "Remove"
const LISTING_PROJECTS = "Listing projects…"
const PROJECT_PATH = "Absolute path of a directory"
const BRANCH_NAME = "Branch, or empty for a new name"
const CANCEL = "Cancel"
const DISMISS = "Dismiss"

export function worktreeName(worktree: Worktree): string {
  return worktree.branch ?? baseName(worktree.root)
}

export function removalQuestion(worktree: Worktree): string {
  return `Remove ${worktreeName(worktree)}? Its branch stays, and its sessions move to the main checkout.`
}

/** Whether `row` is the project or worktree picked now. */
function usePicked(row: { root: string; node?: NodeId; instance?: string }): boolean {
  return useApp((state) => state.group?.root === row.root && nodeOf(state.group) === nodeOf(row) && state.group?.instance === row.instance)
}

/** Picks a group to list, and leaves any open session so the page shows the group. */
function usePick(): (group: SessionGroup | null) => void {
  const pickProject = useApp((state) => state.pickProject)
  const leaveSession = useLeaveSession()
  return (group) => {
    pickProject(group)
    leaveSession()
  }
}

/** What a node refused for `row`, until dismissed. */
function Refusal({ row }: { row: string }) {
  const refusal = useApp((state) => state.refusals[row])
  const dismiss = useApp((state) => state.dismissRefusal)
  if (refusal === undefined) {
    return null
  }
  return (
    <p role="alert" className="flex items-start gap-1 px-2 py-1 text-xs text-destructive" data-testid="refusal">
      <span className="min-w-0 flex-1 break-words">
        <ServerText message={refusal} />
      </span>
      <button type="button" onClick={() => dismiss(row)} aria-label={DISMISS} className="shrink-0">
        <XIcon className="size-3" />
      </button>
    </p>
  )
}

/** One field and its submit button, closed by Cancel or once it succeeds. */
function InlineForm({
  label,
  placeholder,
  action,
  testId,
  required,
  submit,
  close,
}: {
  label: string
  placeholder: string
  action: string
  testId: string
  required: boolean
  submit: (value: string) => Promise<boolean>
  close: () => void
}) {
  const [value, setValue] = useState("")
  const [sending, setSending] = useState(false)
  const send = async (event: FormEvent) => {
    event.preventDefault()
    setSending(true)
    const done = await submit(value)
    setSending(false)
    if (done) {
      close()
    }
  }
  return (
    <form className="flex flex-col gap-1 px-2 py-1" onSubmit={(event) => void send(event)} data-testid={testId}>
      <Input
        value={value}
        onChange={(event) => setValue(event.target.value)}
        placeholder={placeholder}
        aria-label={label}
        className="h-7 text-xs"
        required={required}
        autoFocus
      />
      <div className="flex gap-1">
        <Button type="submit" size="sm" className="h-6 text-xs" disabled={sending}>
          {action}
        </Button>
        <Button type="button" size="sm" variant="ghost" className="h-6 text-xs" onClick={close}>
          {CANCEL}
        </Button>
      </div>
    </form>
  )
}

function WorktreeRow({ worktree, reachable }: { worktree: Worktree; reachable: boolean }) {
  const picked = usePicked(worktree)
  const pick = usePick()
  const chatIn = useApp((state) => state.chatIn)
  const removeWorktree = useApp((state) => state.removeWorktree)
  const [confirming, setConfirming] = useState(false)
  const remove = async () => {
    setConfirming(false)
    await removeWorktree(worktree)
  }
  return (
    <SidebarMenuSubItem data-testid="worktree" data-worktree-id={worktree.id}>
      <div className="flex items-center">
        <SidebarMenuSubButton asChild isActive={picked} className="min-w-0 flex-1">
          <button type="button" onClick={() => pick(worktreeGroup(worktree))} title={worktree.root}>
            <GitBranchIcon />
            <span>{worktreeName(worktree)}</span>
          </button>
        </SidebarMenuSubButton>
        <Button
          size="icon"
          variant="ghost"
          className="size-6"
          title={NEW_CHAT}
          aria-label={`${NEW_CHAT} in ${worktreeName(worktree)}`}
          disabled={!reachable}
          onClick={() => void chatIn(worktreeGroup(worktree))}
          data-testid="worktree-new-chat"
        >
          <MessageSquarePlusIcon />
        </Button>
        <Button
          size="icon"
          variant="ghost"
          className="size-6"
          title={`${REMOVE} ${worktreeName(worktree)}`}
          aria-label={`${REMOVE} ${worktreeName(worktree)}`}
          disabled={!reachable}
          onClick={() => setConfirming(true)}
          data-testid="remove-worktree"
        >
          <Trash2Icon />
        </Button>
      </div>
      {confirming && reachable && (
        <div className="flex flex-col gap-1 px-2 py-1 text-xs" data-testid="confirm-removal">
          <span>{removalQuestion(worktree)}</span>
          <div className="flex gap-1">
            <Button size="sm" variant="destructive" className="h-6 text-xs" onClick={() => void remove()} data-testid="confirm-remove">
              {REMOVE}
            </Button>
            <Button size="sm" variant="ghost" className="h-6 text-xs" onClick={() => setConfirming(false)}>
              {CANCEL}
            </Button>
          </div>
        </div>
      )}
      <Refusal row={refusalRow(worktree.id, nodeOf(worktree), worktree.instance)} />
    </SidebarMenuSubItem>
  )
}

/** The linked worktrees of a repository's project, and a new one. The main
 * checkout is the project's own row. */
function Worktrees({ project, worktrees, reachable }: { project: Project; worktrees: Worktree[]; reachable: boolean }) {
  const createWorktree = useApp((state) => state.createWorktree)
  const [creating, setCreating] = useState(false)
  return (
    <SidebarMenuSub data-testid="worktrees">
      {worktrees
        .filter((worktree) => !worktree.main)
        .map((worktree) => (
          <WorktreeRow key={worktree.id} worktree={worktree} reachable={reachable} />
        ))}
      <SidebarMenuSubItem>
        {creating && reachable ? (
          <InlineForm
            label={`${NEW_WORKTREE} of ${project.name}`}
            placeholder={BRANCH_NAME}
            action={NEW_WORKTREE}
            testId="new-worktree-form"
            required={false}
            submit={(branch) => createWorktree(project.id, branch, nodeOf(project), project.instance)}
            close={() => setCreating(false)}
          />
        ) : (
          <SidebarMenuSubButton asChild size="sm" aria-disabled={!reachable}>
            <button type="button" disabled={!reachable} onClick={() => setCreating(true)} data-testid="new-worktree">
              <PlusIcon />
              <span>{NEW_WORKTREE}</span>
            </button>
          </SidebarMenuSubButton>
        )}
        <Refusal row={refusalRow(project.id, nodeOf(project), project.instance)} />
      </SidebarMenuSubItem>
    </SidebarMenuSub>
  )
}

function ProjectRow({ project, reachable }: { project: Project; reachable: boolean }) {
  const picked = usePicked(project)
  const pick = usePick()
  const chatIn = useApp((state) => state.chatIn)
  return (
    <SidebarMenuItem data-testid="project-item">
      <SidebarMenuButton
        size="sm"
        isActive={picked}
        onClick={() => pick(projectGroup(project))}
        title={project.root}
        data-testid="project"
        data-project-id={project.id}
      >
        <FolderIcon />
        <span>{project.name}</span>
      </SidebarMenuButton>
      <SidebarMenuAction
        title={`${NEW_CHAT} in ${project.name}`}
        disabled={!reachable}
        onClick={() => void chatIn(projectGroup(project))}
        data-testid="project-new-chat"
      >
        <MessageSquarePlusIcon />
        <span className="sr-only">{`${NEW_CHAT} in ${project.name}`}</span>
      </SidebarMenuAction>
      {project.worktrees !== null && <Worktrees project={project} worktrees={project.worktrees} reachable={reachable} />}
    </SidebarMenuItem>
  )
}

/** The name the sidebar gives `node`'s projects, with its state while it
 * cannot be reached. */
function machineHeading(state: AppState, node: NodeId, alone: boolean): string {
  if (node === SELF_NODE) return alone ? PROJECTS_LABEL : THIS_MACHINE
  const reach = machineOf(state, node)?.reach ?? "online"
  const label = nodeLabel(state, node)
  return reach === "online" ? label : `${label} · ${REACH_TEXT[reach]}`
}

/** One machine's projects, each repository's worktrees under it. The
 * server's own come first and offer every project; a machine the page
 * cannot reach keeps what it listed, read-only. */
function MachineProjects({ node, alone }: { node: NodeId; alone: boolean }) {
  const heading = useApp((state) => machineHeading(state, node, alone))
  const projects = useApp((state) => projectsOf(state, node))
  const projectsError = useApp((state) => (node === SELF_NODE ? state.projectsError : null))
  const reachable = useApp((state) => machineReachable(state, node))
  const allPicked = useApp((state) => state.group === null)
  const pick = usePick()
  const addProject = useApp((state) => state.addProject)
  const [adding, setAdding] = useState(false)
  const own = node === SELF_NODE
  return (
    <SidebarGroup data-testid="machine-projects" data-node={node}>
      <SidebarGroupLabel>{heading}</SidebarGroupLabel>
      {reachable && (
        <SidebarGroupAction title={ADD_PROJECT} onClick={() => setAdding(!adding)} data-testid="add-project">
          <PlusIcon />
          <span className="sr-only">{own ? ADD_PROJECT : `${ADD_PROJECT} on ${heading}`}</span>
        </SidebarGroupAction>
      )}
      <SidebarGroupContent>
        {adding && reachable && (
          <InlineForm
            label={ADD_PROJECT}
            placeholder={PROJECT_PATH}
            action={ADD_PROJECT}
            testId="add-project-form"
            required
            submit={(path) => addProject(path, node)}
            close={() => setAdding(false)}
          />
        )}
        <Refusal row={refusalRow(ADDING, node)} />
        {projectsError !== null ? (
          <Note text={projectsError} testId="projects-error" />
        ) : projects === null ? (
          reachable && <Note text={LISTING_PROJECTS} />
        ) : projects.length === 0 && (alone || !own) ? (
          <Note text={NO_PROJECTS} />
        ) : (
          <SidebarMenu data-testid="projects">
            {own && (
              <SidebarMenuItem>
                <SidebarMenuButton size="sm" isActive={allPicked} onClick={() => pick(null)} data-testid="all-projects">
                  <span>{ALL_PROJECTS}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            )}
            {projects.map((project) => (
              <ProjectRow key={`${project.instance ?? ""}/${project.id}`} project={project} reachable={reachable} />
            ))}
          </SidebarMenu>
        )}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}

/** Every machine's projects, the server's own first, then each paired
 * machine's. Picking a row lists below every session it groups, in its
 * directory or any below it. */
export function ProjectTree() {
  const machines = useApp(useShallow((state) => remoteMachines(state).map((node) => node.id)))
  return (
    <>
      <MachineProjects node={SELF_NODE} alone={machines.length === 0} />
      {machines.map((node) => (
        <MachineProjects key={node} node={node} alone={false} />
      ))}
    </>
  )
}
