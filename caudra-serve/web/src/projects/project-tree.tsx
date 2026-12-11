import {
  ChevronRightIcon,
  CopyIcon,
  FolderIcon,
  GitBranchIcon,
  GitBranchPlusIcon,
  KanbanIcon,
  MessageSquarePlusIcon,
  PlusIcon,
  Trash2Icon,
  UploadIcon,
  XIcon,
} from "lucide-react"
import { cn } from "cn"
import { Fragment, useContext, useState, type ComponentProps, type FormEvent, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { UNTITLED } from "@/sessions/send-to"
import { scopeKey, type WorktreeRef } from "@/center/model"
import { terminalLabel } from "@/terminal/api"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { ServerText } from "#web/components/server-text"
import { Button } from "#web/components/ui/button"
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { MenuActions } from "#web/components/ui/menu-parts"
import { Input } from "#web/components/ui/input"
import { CloneForm, CloneFromService, CloningProjects } from "#web/integrations/repositories/clone"
import { PublishForm, PUBLISH_TO, usePublishDestinations, type Destination } from "#web/integrations/repositories/publish"
import {
  SidebarGroup,
  SidebarGroupAction,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
  useSidebar,
} from "#web/components/ui/sidebar"
import { copy } from "#web/lib/clipboard"
import { HOLD_FOR_MENU } from "#web/lib/long-press"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { REACH_TEXT } from "#web/nodes/machine"
import { baseName } from "@/lib/paths"
import { NO_PROJECTS, PLACE_SEPARATOR, projectGroup, worktreeGroup, worktreeName, type Blocker, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { JumpLink, PickedContext, useFollowLayout, type Jump } from "#web/projects/jump"
import { FolderPicker } from "#web/projects/folder-picker"
import { ADD } from "#web/projects/folder-words"
import { RemoveProjectDialog, RemoveWorktreeDialog } from "#web/projects/remove-project"
import { usePlacesActivity, useProjectActivity } from "#web/projects/use-place-activity"
import { OriginChip } from "#web/sessions/origin-chip"
import { MADE_BY, makerOf, subtree, worktreeForest, type WorktreeNode } from "@/projects/forest"
import { useLeaveSession } from "#web/router"
import { ActivityMark } from "#web/sessions/activity-mark"
import { Note } from "#web/sessions/session-list"
import { useOpenInTab } from "#web/workbench/open"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import {
  ADDING,
  machineOf,
  machineReachable,
  hubName,
  nodeLabel,
  projectsOf,
  refusalRow,
  remoteMachines,
  StoreContext,
  useApp,
  type AppState,
} from "@/store"

export const PROJECTS_LABEL = "Projects"
export const ALL_PROJECTS = "All projects"
export const ADD_PROJECT = "Add project"
export const NEW_WORKTREE = "New worktree"
export const NEW_CHAT = "New session"
export const REMOVE = "Remove"
export const OPEN_BOARD = "Open board"
const LISTING_PROJECTS = "Listing projects…"
const BRANCH_NAME = "Branch, or empty for a new name"
const CANCEL = "Cancel"
const DISMISS = "Dismiss"
export const COPY_PATH = "Copy path"
const PATH = "Path"
const SHOW = "Show"
const HIDE = "Hide"
const WORKTREES_UNDER = "worktrees under"
const WITH_WORKTREES_UNDER = "With the worktrees under it"
const ACTIONS_FOR = "Actions for"
/** Where this browser remembers a worktree row whose worktrees it hides. */
const FOLDED_KEY = "caudra-sidebar-folded-"
const FOLDED = "folded"
/** How deep worktrees under worktrees indent before they line up, as the sidebar is narrow. */
const MAX_INDENT_DEPTH = 3

/** Shows a row's actions once a pointer or the keyboard reaches the row; a small screen or a touch screen always shows them. */
const ON_ROW = "md:pointer-fine:opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100"
/** Keeps a row's menu button shown while its menu is open. */
const MENU_OPEN = "has-data-[state=open]:opacity-100"

/** Whether `row` is the project or worktree row picked now. */
function usePicked(row: SessionGroup): boolean {
  return useApp((state) => state.group !== null && scopeKey(state.group) === scopeKey(row))
}

/** Picks a group to list and shows its tabs, with the session of their
 * focused chat open, else none. Picking the group picked already leaves
 * any open session, so the page shows the group. */
export function usePick(): (group: SessionGroup | null) => void {
  const store = useContext(StoreContext)!
  const leaveSession = useLeaveSession()
  const follow = useFollowLayout()
  const picked = useContext(PickedContext)
  return (group) => {
    const before = store.getState().center
    store.getState().pickProject(group)
    if (store.getState().center === before) leaveSession()
    else follow()
    picked()
  }
}

/** Opens the board of `tree` and closes what holds the tree. */
function useOpenBoard(): (tree: Worktree) => void {
  const openInTab = useOpenInTab()
  const picked = useContext(PickedContext)
  const { setOpenMobile } = useSidebar()
  return (tree) => {
    openInTab.board(worktreeRefOf(tree))
    picked()
    setOpenMobile(false)
  }
}

function RowButton({
  label,
  testId,
  ...props
}: { label: string; testId: string } & Pick<ComponentProps<typeof Button>, "disabled" | "onClick" | "children">) {
  return (
    <Button
      size="icon"
      variant="ghost"
      className={cn("size-6 shrink-0", ON_ROW)}
      title={label}
      aria-label={label}
      data-testid={testId}
      {...props}
    />
  )
}

/** A row, its buttons, and a ⋯ menu of its `actions`, which a right click or a held finger also opens after `newChat`. */
function RowMenus({
  label,
  testId,
  newChat,
  actions,
  children,
}: {
  label: string
  testId: string
  newChat: RowAction
  actions: RowAction[]
  children: ReactNode
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div className={cn("group/row flex items-center", HOLD_FOR_MENU)}>
          {children}
          <div className={cn("flex shrink-0", ON_ROW, MENU_OPEN)}>
            <RowMenu label={label} actions={actions} testId={testId} />
          </div>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="w-52">
        <MenuActions kind="context" actions={[newChat, ...actions]} />
      </ContextMenuContent>
    </ContextMenu>
  )
}

/** What a menu calls publishing to `destination`, naming its host when another destination shares its service's name. */
function publishLabel(destination: Destination, destinations: Destination[]): string {
  const { descriptor, connection } = destination
  const shared = destinations.filter((other) => other.descriptor.name === descriptor.name).length > 1
  return `${PUBLISH_TO} ${shared ? `${descriptor.name} (${connection.host})` : descriptor.name}…`
}

/** Where a refused row is: its node, its directory, and its checkout when it is one. */
interface RefusedAt {
  node: NodeId
  root: string
  worktree?: WorktreeRef
}

/** Links to what a refusal names: its sessions, the changed files of the
 * checkout `at`, and the terminals still listed. */
function BlockerLinks({ blockers, at }: { blockers: Blocker[]; at: RefusedAt }) {
  const terminals = useApp((state) => state.terminals)
  const links = blockers.flatMap((blocker): { key: string; name: string; title?: string; jump: Jump }[] => {
    switch (blocker.kind) {
      case "session":
        return [{ key: `session:${blocker.id}`, name: blocker.name || UNTITLED, jump: { kind: "session", id: blocker.id } }]
      case "file":
        return at.worktree === undefined
          ? []
          : [{ key: `file:${blocker.path}`, name: baseName(blocker.path), title: blocker.path, jump: { kind: "tab", tab: { kind: "diff", ...at.worktree, path: blocker.path, target: "working" }, cwd: at.root } }]
      case "terminal": {
        const terminal = terminals.find((listed) => listed.id === blocker.id && nodeOf(listed) === at.node)
        return terminal === undefined
          ? []
          : [{ key: `terminal:${blocker.id}`, name: terminalLabel(terminal), jump: { kind: "tab", tab: { kind: "terminal", id: terminal.id, node: at.node }, cwd: terminal.cwd } }]
      }
    }
  })
  if (links.length === 0) return null
  return (
    <p className="px-2 pb-1 text-xs text-muted-foreground" data-testid="refusal-blockers">
      {links.map(({ key, name, title, jump }, index) => (
        <Fragment key={key}>
          {index > 0 && PLACE_SEPARATOR}
          <JumpLink jump={jump} title={title}>
            {name}
          </JumpLink>
        </Fragment>
      ))}
    </p>
  )
}

/** What a node refused for `row`, until dismissed, with links to what it names. */
function Refusal({ row, at }: { row: string; at?: RefusedAt }) {
  const refusal = useApp((state) => state.refusals[row])
  const blockers = useApp((state) => state.refusalBlockers[row])
  const dismiss = useApp((state) => state.dismissRefusal)
  if (refusal === undefined) {
    return null
  }
  return (
    <>
      <p role="alert" className="flex items-start gap-1 px-2 py-1 text-xs text-destructive" data-testid="refusal">
        <span className="min-w-0 flex-1 break-words">
          <ServerText message={refusal} />
        </span>
        <button type="button" onClick={() => dismiss(row)} aria-label={DISMISS} className="shrink-0">
          <XIcon className="size-3" />
        </button>
      </p>
      {at !== undefined && blockers !== undefined && <BlockerLinks blockers={blockers} at={at} />}
    </>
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

/** Whether the worktrees under `node` are hidden, which this browser
 * remembers for its row, and a way to hide or show them. Picking a row
 * among them shows them. */
function useFolded(node: WorktreeNode): [boolean, (folded: boolean) => void] {
  const key = `${FOLDED_KEY}${scopeKey(worktreeGroup(node.worktree))}`
  const [folded, setFolded] = useState(() => localStorage.getItem(key) !== null)
  const pickedBelow = useApp((state) => {
    const group = state.group === null ? null : scopeKey(state.group)
    return subtree(node).some((tree, index) => index > 0 && scopeKey(worktreeGroup(tree)) === group) ? group : null
  })
  const [revealed, setRevealed] = useState<string | null>(null)
  if (pickedBelow !== revealed) {
    setRevealed(pickedBelow)
    if (pickedBelow !== null) setFolded(false)
  }
  const fold = (next: boolean) => {
    setFolded(next)
    if (next) localStorage.setItem(key, FOLDED)
    else localStorage.removeItem(key)
  }
  return [folded, fold]
}

/** A linked worktree, the session that added it, and the worktrees sessions
 * working in it added under it. A folded row tells what its whole subtree does. */
function WorktreeRow({ node, reachable }: { node: WorktreeNode; reachable: boolean }) {
  const { worktree, children } = node
  const picked = usePicked(worktreeGroup(worktree))
  const pick = usePick()
  const chatIn = useApp((state) => state.chatIn)
  const openBoard = useOpenBoard()
  const [removing, setRemoving] = useState(false)
  const [folded, fold] = useFolded(node)
  const shown = folded ? subtree(node) : [worktree]
  const activity = usePlacesActivity(nodeOf(worktree), shown.map((tree) => tree.root))
  const newChat = () => void chatIn(worktreeGroup(worktree))
  const name = worktreeName(worktree)
  const foldLabel = `${folded ? SHOW : HIDE} ${WORKTREES_UNDER} ${name}`
  const actions: RowAction[] = [
    { label: OPEN_BOARD, icon: KanbanIcon, disabled: !reachable, onSelect: () => openBoard(worktree) },
    { label: COPY_PATH, icon: CopyIcon, onSelect: () => copy(worktree.root, PATH) },
    { label: `${REMOVE}…`, icon: Trash2Icon, destructive: true, disabled: !reachable, movesFocus: true, onSelect: () => setRemoving(true), testId: "remove-worktree" },
  ]
  return (
    <SidebarMenuSubItem data-testid="worktree" data-worktree-id={worktree.id}>
      <RowMenus
        label={`${ACTIONS_FOR} ${name}`}
        testId="worktree-actions"
        newChat={{ label: NEW_CHAT, icon: MessageSquarePlusIcon, disabled: !reachable, onSelect: newChat }}
        actions={actions}
      >
        <SidebarMenuSubButton asChild isActive={picked} className="min-w-0 flex-1">
          <button type="button" onClick={() => pick(worktreeGroup(worktree))} title={worktree.root}>
            <GitBranchIcon />
            <span className="truncate">{name}</span>
            <ActivityMark activity={activity} prefix={folded ? `${WITH_WORKTREES_UNDER}: ` : ""} />
          </button>
        </SidebarMenuSubButton>
        <OriginChip origin={makerOf(worktree)} made={MADE_BY} live testId="worktree-origin" className="mx-1" />
        {children.length > 0 && (
          <Button
            size="icon"
            variant="ghost"
            className="size-6 shrink-0"
            aria-expanded={!folded}
            aria-label={foldLabel}
            title={foldLabel}
            data-testid="fold-worktrees"
            onClick={() => fold(!folded)}
          >
            <ChevronRightIcon className={cn("transition-transform", !folded && "rotate-90")} />
          </Button>
        )}
        <RowButton label={`${NEW_CHAT} in ${name}`} testId="worktree-new-chat" disabled={!reachable} onClick={newChat}>
          <MessageSquarePlusIcon />
        </RowButton>
      </RowMenus>
      {removing && reachable && <RemoveWorktreeDialog worktree={worktree} close={() => setRemoving(false)} />}
      <Refusal row={refusalRow(worktree.id, nodeOf(worktree))} at={{ node: nodeOf(worktree), root: worktree.root, worktree: worktreeRefOf(worktree) }} />
      {children.length > 0 && !folded && (
        <SidebarMenuSub data-testid="worktrees-under" className={cn(node.depth + 1 >= MAX_INDENT_DEPTH && "mx-0 translate-x-0 border-l-0 px-0")}>
          {children.map((child) => (
            <WorktreeRow key={child.worktree.id} node={child} reachable={reachable} />
          ))}
        </SidebarMenuSub>
      )}
    </SidebarMenuSubItem>
  )
}

/** A project, the main checkout of its repository, and its linked
 * worktrees under it. */
function ProjectRow({ project, reachable }: { project: Project; reachable: boolean }) {
  const picked = usePicked(projectGroup(project))
  const pick = usePick()
  const chatIn = useApp((state) => state.chatIn)
  const createWorktree = useApp((state) => state.createWorktree)
  const openBoard = useOpenBoard()
  const [creating, setCreating] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [publishing, setPublishing] = useState<Destination | null>(null)
  const linked = worktreeForest(project)
  const main = project.worktrees?.find(worktree => worktree.main)
  const publishable = reachable ? main : undefined
  const destinations = usePublishDestinations(publishable)
  const activity = useProjectActivity(project)
  const forming = creating && reachable
  const newChat = () => void chatIn(projectGroup(project))
  const actions: RowAction[] = [
    ...(project.worktrees === null
      ? []
      : [{ label: `${NEW_WORKTREE}…`, icon: GitBranchPlusIcon, disabled: !reachable, movesFocus: true, onSelect: () => setCreating(true), testId: "new-worktree" }]),
    ...(main ? [{ label: OPEN_BOARD, icon: KanbanIcon, disabled: !reachable, onSelect: () => openBoard(main) }] : []),
    { label: COPY_PATH, icon: CopyIcon, onSelect: () => copy(project.root, PATH) },
    ...destinations.map((destination) => ({
      label: publishLabel(destination, destinations),
      icon: UploadIcon,
      movesFocus: true,
      onSelect: () => setPublishing(destination),
    })),
    { label: `${REMOVE}…`, icon: Trash2Icon, destructive: true, disabled: !reachable, movesFocus: true, onSelect: () => setRemoving(true), testId: "remove-project" },
  ]
  return (
    <SidebarMenuItem data-testid="project-item">
      <RowMenus
        label={`${ACTIONS_FOR} ${project.name}`}
        testId="project-actions"
        newChat={{ label: NEW_CHAT, icon: MessageSquarePlusIcon, disabled: !reachable, onSelect: newChat }}
        actions={actions}
      >
        <SidebarMenuButton
          size="sm"
          isActive={picked}
          onClick={() => pick(projectGroup(project))}
          title={project.root}
          className="min-w-0 flex-1"
          data-testid="project"
          data-project-id={project.id}
        >
          <FolderIcon />
          <span className="truncate">{project.name}</span>
          <ActivityMark activity={activity} />
        </SidebarMenuButton>
        <RowButton label={`${NEW_CHAT} in ${project.name}`} testId="project-new-chat" disabled={!reachable} onClick={newChat}>
          <MessageSquarePlusIcon />
        </RowButton>
      </RowMenus>
      {removing && reachable && <RemoveProjectDialog project={project} close={() => setRemoving(false)} />}
      {(linked.length > 0 || forming) && (
        <SidebarMenuSub data-testid="worktrees">
          {linked.map((node) => (
            <WorktreeRow key={node.worktree.id} node={node} reachable={reachable} />
          ))}
          {forming && (
            <SidebarMenuSubItem>
              <InlineForm
                label={`${NEW_WORKTREE} of ${project.name}`}
                placeholder={BRANCH_NAME}
                action={NEW_WORKTREE}
                testId="new-worktree-form"
                required={false}
                submit={(branch) => createWorktree(project.id, branch, nodeOf(project))}
                close={() => setCreating(false)}
              />
            </SidebarMenuSubItem>
          )}
        </SidebarMenuSub>
      )}
      <Refusal row={refusalRow(project.id, nodeOf(project))} at={{ node: nodeOf(project), root: project.root }} />
      {publishable && publishing && <PublishForm tree={publishable} destination={publishing} close={() => setPublishing(null)} />}
    </SidebarMenuItem>
  )
}

/** The name the sidebar gives `node`'s projects, with its state while it
 * cannot be reached. */
function machineHeading(state: AppState, node: NodeId, alone: boolean): string {
  if (node === SELF_NODE) return alone ? PROJECTS_LABEL : hubName(state)
  const reach = machineOf(state, node)?.reach ?? "online"
  const label = nodeLabel(state, node)
  return reach === "online" ? label : `${label} · ${REACH_TEXT[reach]}`
}

/** One machine's projects, each repository's worktrees under it. The
 * server's own come first and offer every project; a machine the page
 * cannot reach keeps what it listed, read-only. */
function MachineProjects({ node, alone, all }: { node: NodeId; alone: boolean; all: boolean }) {
  const heading = useApp((state) => machineHeading(state, node, alone))
  const projects = useApp((state) => projectsOf(state, node))
  const projectsError = useApp((state) => (node === SELF_NODE ? state.projectsError : null))
  const reachable = useApp((state) => machineReachable(state, node))
  const allPicked = useApp((state) => state.group === null)
  const pick = usePick()
  const addProject = useApp((state) => state.addProject)
  const store = useContext(StoreContext)!
  const [adding, setAdding] = useState(false)
  const [cloning, setCloning] = useState<string | null>(null)
  const own = node === SELF_NODE
  const addingRow = refusalRow(ADDING, node)
  const listedRows = new Map(
    (projects ?? []).flatMap((project) => [
      ...(project.worktrees ?? []).map((tree) => [tree.root, worktreeGroup(tree)] as const),
      [project.root, projectGroup(project)] as const,
    ])
  )
  return (
    <SidebarGroup data-testid="machine-projects" data-node={node}>
      <SidebarGroupLabel>{heading}</SidebarGroupLabel>
      {reachable && (
        <SidebarGroupAction title={ADD_PROJECT} onClick={() => setAdding(true)} data-testid="add-project">
          <PlusIcon />
          <span className="sr-only">{own ? ADD_PROJECT : `${ADD_PROJECT} on ${heading}`}</span>
        </SidebarGroupAction>
      )}
      <SidebarGroupContent>
        {adding && reachable && (
          <FolderPicker
            node={node}
            title={ADD_PROJECT}
            action={ADD}
            offerGit
            isListed={(path) => listedRows.has(path)}
            pick={async (path, git) => {
              const listed = listedRows.get(path)
              if (listed !== undefined) {
                pick(listed)
                return null
              }
              if (await addProject(path, node, { git })) return null
              const refused = store.getState().refusals[addingRow] ?? null
              store.getState().dismissRefusal(addingRow)
              return refused
            }}
            close={() => setAdding(false)}
            extra={(shown) => (
              <CloneFromService
                onClick={() => {
                  setAdding(false)
                  setCloning(shown ?? "")
                }}
              />
            )}
          />
        )}
        {cloning !== null && <CloneForm node={node} parent={cloning} close={() => setCloning(null)} />}
        <CloningProjects node={node} />
        <Refusal row={addingRow} />
        {projectsError !== null ? (
          <Note text={projectsError} testId="projects-error" />
        ) : projects === null ? (
          reachable && <Note text={LISTING_PROJECTS} />
        ) : projects.length === 0 && (alone || !own) ? (
          <div className="flex flex-col gap-2">
            <Note text={NO_PROJECTS} />
            {reachable && (
              <Button type="button" variant="outline" size="sm" className="mx-2 self-start pointer-coarse:min-h-11" onClick={() => setAdding(true)} data-testid="add-project-empty">
                <PlusIcon />
                {ADD_PROJECT}
              </Button>
            )}
          </div>
        ) : (
          <SidebarMenu data-testid="projects">
            {own && all && (
              <SidebarMenuItem>
                <SidebarMenuButton size="sm" isActive={allPicked} onClick={() => pick(null)} data-testid="all-projects">
                  <span>{ALL_PROJECTS}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            )}
            {projects.map((project) => (
              <ProjectRow key={project.id} project={project} reachable={reachable} />
            ))}
          </SidebarMenu>
        )}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}

/** Every machine's projects, the server's own first, then each paired
 * machine's. Picking a row lists every session it groups, in its
 * directory or any below it. `all` offers the row that lists every
 * project. */
export function ProjectTree({ all = true }: { all?: boolean }) {
  const machines = useApp(useShallow((state) => remoteMachines(state).map((node) => node.id)))
  return (
    <>
      <MachineProjects node={SELF_NODE} alone={machines.length === 0} all={all} />
      {machines.map((node) => (
        <MachineProjects key={node} node={node} alone={false} all={all} />
      ))}
    </>
  )
}
