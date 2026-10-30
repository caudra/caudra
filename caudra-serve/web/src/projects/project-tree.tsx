import { FolderIcon, GitBranchIcon, MessageSquarePlusIcon, PlusIcon, Trash2Icon, XIcon } from "lucide-react"
import { useState, type FormEvent } from "react"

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
import { baseName } from "@/lib/paths"
import { projectGroup, worktreeGroup, type Project, type Worktree } from "@/projects/api"
import { Note } from "@/sessions/session-list"
import { ADDING, useApp } from "@/store"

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

/** What the server refused for `row`, until dismissed. */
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

function WorktreeRow({ worktree }: { worktree: Worktree }) {
  const picked = useApp((state) => state.group?.root === worktree.root)
  const pickProject = useApp((state) => state.pickProject)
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
          <button type="button" onClick={() => pickProject(worktreeGroup(worktree))} title={worktree.root}>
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
          onClick={() => setConfirming(true)}
          data-testid="remove-worktree"
        >
          <Trash2Icon />
        </Button>
      </div>
      {confirming && (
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
      <Refusal row={worktree.id} />
    </SidebarMenuSubItem>
  )
}

/** The linked worktrees of a repository's project, and a new one. The main
 * checkout is the project's own row. */
function Worktrees({ project, worktrees }: { project: Project; worktrees: Worktree[] }) {
  const createWorktree = useApp((state) => state.createWorktree)
  const [creating, setCreating] = useState(false)
  return (
    <SidebarMenuSub data-testid="worktrees">
      {worktrees
        .filter((worktree) => !worktree.main)
        .map((worktree) => (
          <WorktreeRow key={worktree.id} worktree={worktree} />
        ))}
      <SidebarMenuSubItem>
        {creating ? (
          <InlineForm
            label={`${NEW_WORKTREE} of ${project.name}`}
            placeholder={BRANCH_NAME}
            action={NEW_WORKTREE}
            testId="new-worktree-form"
            required={false}
            submit={(branch) => createWorktree(project.id, branch)}
            close={() => setCreating(false)}
          />
        ) : (
          <SidebarMenuSubButton asChild size="sm">
            <button type="button" onClick={() => setCreating(true)} data-testid="new-worktree">
              <PlusIcon />
              <span>{NEW_WORKTREE}</span>
            </button>
          </SidebarMenuSubButton>
        )}
        <Refusal row={project.id} />
      </SidebarMenuSubItem>
    </SidebarMenuSub>
  )
}

function ProjectRow({ project }: { project: Project }) {
  const picked = useApp((state) => state.group?.root === project.root)
  const pickProject = useApp((state) => state.pickProject)
  const chatIn = useApp((state) => state.chatIn)
  return (
    <SidebarMenuItem data-testid="project-item">
      <SidebarMenuButton
        size="sm"
        isActive={picked}
        onClick={() => pickProject(projectGroup(project))}
        title={project.root}
        data-testid="project"
        data-project-id={project.id}
      >
        <FolderIcon />
        <span>{project.name}</span>
      </SidebarMenuButton>
      <SidebarMenuAction
        title={`${NEW_CHAT} in ${project.name}`}
        onClick={() => void chatIn(projectGroup(project))}
        data-testid="project-new-chat"
      >
        <MessageSquarePlusIcon />
        <span className="sr-only">{`${NEW_CHAT} in ${project.name}`}</span>
      </SidebarMenuAction>
      {project.worktrees !== null && <Worktrees project={project} worktrees={project.worktrees} />}
    </SidebarMenuItem>
  )
}

/** Every project, each repository's worktrees under it. Picking a row lists
 * below every session it groups, in its directory or any below it. */
export function ProjectTree() {
  const projectTree = useApp((state) => state.projectTree)
  const projectsError = useApp((state) => state.projectsError)
  const allPicked = useApp((state) => state.group === null)
  const pickProject = useApp((state) => state.pickProject)
  const addProject = useApp((state) => state.addProject)
  const [adding, setAdding] = useState(false)
  return (
    <SidebarGroup>
      <SidebarGroupLabel>{PROJECTS_LABEL}</SidebarGroupLabel>
      <SidebarGroupAction title={ADD_PROJECT} onClick={() => setAdding(!adding)} data-testid="add-project">
        <PlusIcon />
        <span className="sr-only">{ADD_PROJECT}</span>
      </SidebarGroupAction>
      <SidebarGroupContent>
        {adding && (
          <InlineForm
            label={ADD_PROJECT}
            placeholder={PROJECT_PATH}
            action={ADD_PROJECT}
            testId="add-project-form"
            required
            submit={addProject}
            close={() => setAdding(false)}
          />
        )}
        <Refusal row={ADDING} />
        {projectsError !== null ? (
          <Note text={projectsError} testId="projects-error" />
        ) : projectTree === null ? (
          <Note text={LISTING_PROJECTS} />
        ) : projectTree.length === 0 ? (
          <Note text={NO_PROJECTS} />
        ) : (
          <SidebarMenu data-testid="projects">
            <SidebarMenuItem>
              <SidebarMenuButton size="sm" isActive={allPicked} onClick={() => pickProject(null)} data-testid="all-projects">
                <span>{ALL_PROJECTS}</span>
              </SidebarMenuButton>
            </SidebarMenuItem>
            {projectTree.map((project) => (
              <ProjectRow key={project.id} project={project} />
            ))}
          </SidebarMenu>
        )}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
