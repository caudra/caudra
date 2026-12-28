import {
  ChevronRightIcon,
  CopyIcon,
  FolderIcon,
  GitBranchIcon,
  GitBranchPlusIcon,
  KanbanIcon,
  LayoutPanelTopIcon,
  MessageSquarePlusIcon,
  PlusIcon,
  Trash2Icon,
  UploadIcon,
  XIcon,
} from "lucide-react"
import { cn } from "cn"
import { createContext, Fragment, useContext, useLayoutEffect, useRef, useState, type ComponentProps, type FormEvent, type ReactNode } from "react"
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
import { MachineMark } from "#web/nodes/machine-mark"
import { baseName, parentPath } from "@/lib/paths"
import { NO_PROJECTS, PLACE_SEPARATOR, projectGroup, worktreeGroup, worktreeName, type Blocker, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { JumpLink, useFollowLayout, type Jump } from "#web/projects/jump"
import { ADD_PROJECT, AddProjectPicker } from "#web/projects/add-project-picker"
import { RemoveProjectDialog, RemoveWorktreeDialog } from "#web/projects/remove-project"
import { usePlacesActivity, useProjectActivity } from "#web/projects/use-place-activity"
import { OriginChip } from "#web/sessions/origin-chip"
import { MADE_BY, makerOf, subtree, worktreeForest, type WorktreeNode } from "@/projects/forest"
import { ActivityMark } from "#web/sessions/activity-mark"
import { Note } from "#web/sessions/session-list"
import { useOpenInTab } from "#web/workbench/open"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import { maxStickyRows } from "#web/workbench/sticky-rows"
import { hasTheseSpaces, useHeld, useItemMenu } from "#web/spaces/page-scope"
import { useSwitchSpace } from "#web/spaces/switch"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { projectInPickedSpace } from "@/spaces/scope"
import { countText, spaceLabel } from "@/spaces/text"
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
  watchFields,
  type AppState,
} from "@/store"

export const PROJECTS_LABEL = "Projects"
const useProjectRow = watchFields("group", "refusals", "refusalBlockers", "dismissRefusal", "chatIn", "createWorktree", "terminals")
export const ScopePickedContext = createContext<() => void>(() => undefined)
export const ALL_PROJECTS = "All projects"
export { ADD_PROJECT }
export const NEW_WORKTREE = "New worktree"
export const NEW_CHAT = "New session"
export const REMOVE = "Remove"
export const OPEN_BOARD = "Open board"
const LISTING_PROJECTS = "Listing projects…"
const IN_OTHER_SPACES = "more in other spaces"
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
export const DETACHED = "detached HEAD"
export const PRIMARY = "primary"
export const WORKTREES = "worktrees"
export const SHOW_CHECKOUT_TABS = "Show checkout tabs"
export const SHOW_PROJECT_TABS = "Show project tabs"
const FOLDED_KEY = "caudra-sidebar-folded-"
const FOLDED = "folded"
const UNFOLDED = "open"
/** How deep worktrees under worktrees indent before they line up, as the sidebar is narrow. */
const MAX_INDENT_DEPTH = 3

/** Shows a row's actions once a pointer or the keyboard reaches the row; a small screen or a touch screen always shows them. */
const ON_ROW = "md:pointer-fine:opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100"
/** Keeps a row's menu button shown while its menu is open. */
const MENU_OPEN = "has-data-[state=open]:opacity-100"

/** Whether `row` is the project or worktree row picked now. */
function usePicked(row: SessionGroup): boolean {
  return useProjectRow((state) => state.group !== null && scopeKey(state.group) === scopeKey(row))
}

/** Picks a project or worktree row, or every project. The picked space stays while it has the row. */
export function usePick(): (group: SessionGroup | null) => void {
  const store = useContext(StoreContext)!
  const picked = useContext(ScopePickedContext)
  const follow = useFollowLayout()
  return (group) => {
    const state = store.getState()
    if (scopeKey(state.group) !== scopeKey(group)) {
      state.pickProject(group)
      follow()
    }
    picked()
  }
}

/** Opens the board of `tree` and closes what holds the tree. */
function useOpenBoard(): (tree: Worktree) => void {
  const openInTab = useOpenInTab()
  const { setOpenMobile } = useSidebar()
  return (tree) => {
    openInTab.board(worktreeRefOf(tree))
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
      className={cn("row-new-chat size-6 shrink-0", ON_ROW)}
      title={label}
      aria-label={label}
      data-testid={testId}
      {...props}
    />
  )
}

/** A row, its buttons, and a ⋯ menu of its `actions`, which a right click or a held finger also opens after `newChat`. */
function RowMenus({
  pin,
  label,
  testId,
  newChat,
  actions,
  children,
}: {
  pin: number | null
  label: string
  testId: string
  newChat: RowAction
  actions: RowAction[]
  children: ReactNode
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div className={cn("group/row flex items-center", HOLD_FOR_MENU, pin !== null && "project-pin")} style={pin === null ? undefined : { top: `var(--project-pin-${pin}, auto)` }}>
          {children}
          <div className={cn("row-menu flex shrink-0", ON_ROW, MENU_OPEN)}>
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
  const terminals = useProjectRow((state) => state.terminals)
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
  const refusal = useProjectRow((state) => state.refusals[row])
  const blockers = useProjectRow((state) => state.refusalBlockers[row])
  const dismiss = useProjectRow((state) => state.dismissRefusal)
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

function useFolded(row: SessionGroup, descendants: Worktree[], unfolded: boolean) {
  const key = `${FOLDED_KEY}${scopeKey(row)}`
  const [chosen, setChosen] = useState(() => localStorage.getItem(key))
  const group = useProjectRow(state => state.group?.sessions)
  const pickedBelow = group && descendants.some(tree => worktreeGroup(tree).sessions === group) ? group : null
  const [seen, setSeen] = useState(pickedBelow)
  const [revealing, setRevealing] = useState(false)
  if (pickedBelow !== seen) {
    setSeen(pickedBelow)
    setRevealing(pickedBelow !== null)
  }
  const fold = (next: boolean) => {
    const choice = next ? FOLDED : UNFOLDED
    setChosen(choice)
    setRevealing(false)
    localStorage.setItem(key, choice)
  }
  const folded = !revealing && (chosen === null ? !unfolded : chosen !== UNFOLDED)
  return { folded, fold, containsActive: folded && pickedBelow !== null }
}

function FoldButton({ name, folded, fold, project }: { name: string; folded: boolean; fold: (next: boolean) => void; project?: boolean }) {
  const label = `${folded ? SHOW : HIDE} ${WORKTREES_UNDER} ${name}`
  return (
    <Button
      size="icon-xs"
      variant="ghost"
      className="pointer-coarse:size-9"
      aria-expanded={!folded}
      aria-label={label}
      title={label}
      data-testid={project ? "fold-project" : "fold-worktrees"}
      onClick={event => {
        const row = event.currentTarget.closest(".project-pin")
        const nav = row?.closest<HTMLElement>(".project-nav")
        if (row && nav) nav.scrollTop += row.parentElement!.getBoundingClientRect().top - row.getBoundingClientRect().top
        fold(!folded)
      }}
    >
      <ChevronRightIcon className={cn("size-4 motion-safe:transition-transform", !folded && "rotate-90")} />
    </Button>
  )
}

/** A linked worktree, the session that added it, and the worktrees sessions
 * working in it added under it. A folded row tells what its whole subtree does. */
function WorktreeRow({ node, reachable }: { node: WorktreeNode; reachable: boolean }) {
  const { worktree, children } = node
  const picked = usePicked(worktreeGroup(worktree))
  const pick = usePick()
  const chatIn = useProjectRow((state) => state.chatIn)
  const openBoard = useOpenBoard()
  const [removing, setRemoving] = useState(false)
  const descendants = children.flatMap(subtree)
  const { folded, fold, containsActive } = useFolded(worktreeGroup(worktree), descendants, true)
  const shown = folded ? [worktree, ...descendants] : [worktree]
  const activity = usePlacesActivity(nodeOf(worktree), shown.map((tree) => tree.root))
  const newChat = () => void chatIn(worktreeGroup(worktree))
  const name = worktreeName(worktree)
  const actions: RowAction[] = [
    { label: OPEN_BOARD, icon: KanbanIcon, disabled: !reachable, onSelect: () => openBoard(worktree) },
    { label: COPY_PATH, icon: CopyIcon, onSelect: () => copy(worktree.root, PATH) },
    { label: `${REMOVE}…`, icon: Trash2Icon, destructive: true, disabled: !reachable, movesFocus: true, onSelect: () => setRemoving(true), testId: "remove-worktree" },
  ]
  return (
    <SidebarMenuSubItem data-testid="worktree" data-worktree-id={worktree.id}>
      <RowMenus
        pin={children.length > 0 && !folded ? node.depth + 2 : null}
        label={`${ACTIONS_FOR} ${name}`}
        testId="worktree-actions"
        newChat={{ label: NEW_CHAT, icon: MessageSquarePlusIcon, disabled: !reachable, onSelect: newChat }}
        actions={actions}
      >
        {children.length > 0 && <FoldButton name={name} folded={folded} fold={fold} />}
        <SidebarMenuSubButton asChild isActive={picked || containsActive} className="min-w-0 flex-1 gap-1.5 px-1.5 pointer-coarse:h-10">
          <button type="button" aria-current={picked ? "true" : containsActive ? "location" : undefined} onClick={() => pick(worktreeGroup(worktree))} title={worktree.root}>
            <GitBranchIcon />
            <span className="truncate">{name}</span>
            <ActivityMark activity={activity} prefix={folded ? `${WITH_WORKTREES_UNDER}: ` : ""} />
          </button>
        </SidebarMenuSubButton>
        <OriginChip origin={makerOf(worktree)} made={MADE_BY} live testId="worktree-origin" className="mx-1" />
        <RowButton label={`${NEW_CHAT} in ${name}`} testId="worktree-new-chat" disabled={!reachable} onClick={newChat}>
          <MessageSquarePlusIcon />
        </RowButton>
      </RowMenus>
      {removing && reachable && <RemoveWorktreeDialog worktree={worktree} close={() => setRemoving(false)} />}
      <Refusal row={refusalRow(worktree.id, nodeOf(worktree))} at={{ node: nodeOf(worktree), root: worktree.root, worktree: worktreeRefOf(worktree) }} />
      {children.length > 0 && !folded && (
        <SidebarMenuSub data-project-level={node.depth + 3} data-testid="worktrees-under" className={cn("mr-0 ml-2 gap-0 pr-0 pl-1", node.depth + 1 >= MAX_INDENT_DEPTH && "ml-0 translate-x-0 border-l-0 pl-0")}>
          {children.map((child) => (
            <WorktreeRow key={child.worktree.id} node={child} reachable={reachable} />
          ))}
        </SidebarMenuSub>
      )}
    </SidebarMenuSubItem>
  )
}

interface ProjectRowProps {
  project: Project
  reachable: boolean
  duplicate: boolean
  /** The space it belongs to, where that is not the picked one. */
  home: string | undefined
  /** What can be done with the space it belongs to. */
  inSpaces: RowAction[]
}

function ProjectRow({ project, reachable, duplicate, home, inSpaces }: ProjectRowProps) {
  const store = useContext(StoreContext)!
  const current = useProjectRow((state) => state.group?.sessions)
  const pick = usePick()
  const chatIn = useProjectRow((state) => state.chatIn)
  const createWorktree = useProjectRow((state) => state.createWorktree)
  const openBoard = useOpenBoard()
  const [creating, setCreating] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [publishing, setPublishing] = useState<Destination | null>(null)
  const whole = projectGroup(project)
  const trees = project.worktrees ?? []
  const main = trees.find(worktree => worktree.main)
  const sole = trees.length === 1 && main?.root === project.root ? main : undefined
  const checkout = sole && worktreeGroup(sole)
  const checkoutPicked = checkout !== undefined && current === checkout.sessions
  const picked = checkoutPicked || current === whole.sessions
  const linked = worktreeForest(project)
  const foldable = sole === undefined && trees.length > 0
  const active = picked || trees.some(tree => worktreeGroup(tree).sessions === current)
  const { folded, fold, containsActive } = useFolded(whole, trees, active)
  const publishable = reachable ? main : undefined
  const destinations = usePublishDestinations(publishable)
  const activity = useProjectActivity(project)
  const forming = creating && reachable
  const expanded = foldable && !folded
  const other = checkoutPicked ? whole : checkout
  const newChat = () => void chatIn(whole)
  const actions: RowAction[] = [
    ...(project.worktrees === null
      ? []
      : [{ label: `${NEW_WORKTREE}…`, icon: GitBranchPlusIcon, disabled: !reachable, movesFocus: true, onSelect: () => setCreating(true), testId: "new-worktree" }]),
    ...(other
      ? [{ label: checkoutPicked ? SHOW_PROJECT_TABS : SHOW_CHECKOUT_TABS, icon: LayoutPanelTopIcon, visible: () => store.getState().scopeShownAt(other) !== undefined, onSelect: () => pick(other) }]
      : []),
    ...(main ? [{ label: OPEN_BOARD, icon: KanbanIcon, disabled: !reachable, onSelect: () => openBoard(main) }] : []),
    { label: COPY_PATH, icon: CopyIcon, onSelect: () => copy(project.root, PATH) },
    ...inSpaces,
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
        pin={expanded ? 1 : null}
        label={`${ACTIONS_FOR} ${project.name}`}
        testId="project-actions"
        newChat={{ label: NEW_CHAT, icon: MessageSquarePlusIcon, disabled: !reachable, onSelect: newChat }}
        actions={actions}
      >
        {foldable ? <FoldButton project name={project.name} folded={folded} fold={fold} /> : <span aria-hidden className="size-6 shrink-0 max-md:size-11 pointer-coarse:size-11" />}
        <SidebarMenuButton
          isActive={picked || containsActive}
          aria-current={picked ? "true" : containsActive ? "location" : undefined}
          onClick={() => pick(checkout && checkoutPicked ? checkout : whole)}
          title={project.root}
          className="min-w-0 flex-1 gap-1.5 px-1.5 pointer-coarse:h-10"
          data-testid="project"
          data-project-id={project.id}
        >
          <FolderIcon />
          <span className="truncate">
            {project.name}
            {duplicate && <span className="ml-1 text-xs text-muted-foreground">{baseName(parentPath(project.root) ?? project.root)}</span>}
          </span>
          {sole && (
            <span className="@container min-w-0 flex-1" data-testid="project-branch">
              <span className="flex items-center gap-0.5 text-xs font-normal text-muted-foreground @max-[3rem]:sr-only">
                <GitBranchIcon className="size-3!" />
                <span className="truncate">{sole.branch ?? DETACHED}</span>
              </span>
            </span>
          )}
          {foldable && (
            <span className="flex shrink-0 items-center gap-0.5 text-xs font-normal text-muted-foreground tabular-nums" data-testid="project-worktrees">
              <GitBranchIcon className="size-3!" />
              {trees.length}
              <span className="sr-only"> {WORKTREES}</span>
            </span>
          )}
          {home && <span className="ml-auto shrink-0 text-xs font-normal text-muted-foreground" data-testid="project-space">{home}</span>}
          <ActivityMark activity={activity} />
        </SidebarMenuButton>
        <RowButton label={`${NEW_CHAT} in ${project.name}`} testId="project-new-chat" disabled={!reachable} onClick={newChat}>
          <MessageSquarePlusIcon />
        </RowButton>
      </RowMenus>
      {removing && reachable && <RemoveProjectDialog project={project} close={() => setRemoving(false)} />}
      {(expanded || forming) && (
        <SidebarMenuSub data-project-level={2} data-testid="worktrees" className="mr-0 ml-6 gap-0 pr-0 pl-1 max-md:ml-11 pointer-coarse:ml-11">
          {expanded && main && <MainCheckout tree={main} />}
          {expanded && linked.map((node) => (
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

function MainCheckout({ tree }: { tree: Worktree }) {
  const group = worktreeGroup(tree)
  const picked = usePicked(group)
  const pick = usePick()
  const activity = usePlacesActivity(nodeOf(tree), [tree.root])
  return (
    <SidebarMenuSubItem data-testid="main-checkout">
      <SidebarMenuSubButton asChild isActive={picked} className="w-full gap-1.5 px-1.5 pointer-coarse:h-10">
        <button type="button" title={tree.root} aria-current={picked || undefined} onClick={() => pick(group)}>
          <GitBranchIcon />
          <span className="truncate">{tree.branch ?? DETACHED}</span>
          <span className="shrink-0 text-xs text-muted-foreground">{PRIMARY}</span>
          <ActivityMark activity={activity} />
        </button>
      </SidebarMenuSubButton>
    </SidebarMenuSubItem>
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
  const everyProject = useApp((state) => projectsOf(state, node))
  const pickedSpace = useApp(useShallow(({ space, spaces }) => ({ space, spaces })))
  const projects = everyProject?.filter((project) => projectInPickedSpace(pickedSpace, project)) ?? null
  const others = (everyProject?.length ?? 0) - (projects?.length ?? 0)
  const switchTo = useSwitchSpace()
  const { view, space, itemOf } = useHeld("sidebar")
  const inSpaces = useItemMenu("sidebar")
  const keepFocus = useKeptFocus(Boolean(inSpaces.dialogs))
  const hasSpaces = useApp((state) => node === SELF_NODE || remoteMachines(state).some((machine) => machine.id === node && hasTheseSpaces(machine)))
  const homeOf = ({ project_id }: Project) => {
    const home = hasSpaces && project_id && itemOf("project", project_id)?.home
    return view !== null && home && home !== space?.id ? spaceLabel(view, home) : undefined
  }
  const projectsError = useApp((state) => (node === SELF_NODE ? state.projectsError : null))
  const reachable = useApp((state) => machineReachable(state, node))
  const allPicked = useApp((state) => state.group === null)
  const pick = usePick()
  const picked = useContext(ScopePickedContext)
  const [adding, setAdding] = useState(false)
  const [cloning, setCloning] = useState<string | null>(null)
  const own = node === SELF_NODE
  const addingRow = refusalRow(ADDING, node)
  const allProjects = own && all && (
    <SidebarMenuButton isActive={allPicked} aria-current={allPicked || undefined} onClick={() => pick(null)} data-testid="all-projects" className="pointer-coarse:h-10">
      <span>{ALL_PROJECTS}</span>
    </SidebarMenuButton>
  )
  return (
    <SidebarGroup data-testid="machine-projects" data-node={node}>
      <div className="project-pin flex items-center gap-1" style={{ top: "var(--project-pin-0, auto)" }}>
        {alone && all ? <div className="min-w-0 flex-1">{allProjects}</div> : (
          <SidebarGroupLabel className="min-w-0 flex-1 gap-1.5">{!alone && <MachineMark node={node} />}<span className="truncate">{heading}</span></SidebarGroupLabel>
        )}
        {reachable && (
          <SidebarGroupAction className="static shrink-0" title={ADD_PROJECT} onClick={() => setAdding(true)} data-testid="add-project">
            <PlusIcon />
            <span className="sr-only">{own ? ADD_PROJECT : `${ADD_PROJECT} on ${heading}`}</span>
          </SidebarGroupAction>
        )}
      </div>
      <SidebarGroupContent data-project-level={1} tabIndex={-1} className="outline-none" onFocus={keepFocus}>
        {adding && reachable && (
          <AddProjectPicker
            node={node}
            selected={(_, listed) => listed ? pick(listed) : picked()}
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
        {!alone && allProjects}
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
          <SidebarMenu data-testid="projects" className="gap-0">
            {projects.map((project) => (
              <ProjectRow
                key={project.id}
                project={project}
                reachable={reachable}
                duplicate={projects.some(other => other !== project && other.name === project.name)}
                home={homeOf(project)}
                inSpaces={hasSpaces && project.project_id ? inSpaces.actions("project", project.project_id) : []}
              />
            ))}
          </SidebarMenu>
        )}
        {projects !== null && others > 0 && (
          <SidebarMenuButton size="sm" className="text-muted-foreground pointer-coarse:h-10" onClick={() => switchTo(null)} data-testid="projects-elsewhere">{`${countText(others)} ${IN_OTHER_SPACES}`}</SidebarMenuButton>
        )}
        {inSpaces.dialogs}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}

function useProjectPins() {
  const tree = useRef<HTMLDivElement>(null)
  const group = useApp(state => state.group)
  const listed = useApp(state => projectsOf(state, nodeOf(state.group)) !== null)
  useLayoutEffect(() => {
    const root = tree.current!
    const nav = root.closest<HTMLElement>(".project-nav")
    if (!nav) return
    const header = root.querySelector<HTMLElement>(".project-pin")!
    let pins = 0
    let height = 0
    const listTop = () => parseFloat(nav.style.getPropertyValue("--list-top")) || 0
    const reveal = (target: Element) => {
      const level = Number(target.closest<HTMLElement>("[data-project-level]")?.dataset.projectLevel ?? 0)
      const top = nav.getBoundingClientRect().top + listTop() + Math.min(level, pins) * height
      const delta = target.getBoundingClientRect().top - top
      if (delta < 0) nav.scrollTop += delta
    }
    const measure = () => {
      const showing = height === 0
      height = header.getBoundingClientRect().height
      const count = height ? maxStickyRows(nav.clientHeight - listTop(), height) : 0
      for (let i = count; i < pins; i++) root.style.removeProperty(`--project-pin-${i}`)
      for (let i = 0; i < count; i++) root.style.setProperty(`--project-pin-${i}`, `calc(var(--list-top, 0px) + ${i * height}px)`)
      pins = count
      if (showing && height) {
        const current = root.querySelector('[aria-current="true"], [aria-current="location"]')
        if (current) reveal(current)
      }
    }
    const focus = (event: FocusEvent) => {
      if (event.target instanceof Element && event.target.matches(":focus-visible")) reveal(event.target)
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(nav)
    observer.observe(header)
    root.addEventListener("focusin", focus)
    return () => {
      observer.disconnect()
      root.removeEventListener("focusin", focus)
      for (let i = 0; i < pins; i++) root.style.removeProperty(`--project-pin-${i}`)
    }
  }, [group, listed])
  return tree
}

/** Every machine's projects, the server's own first, then each paired
 * machine's. Picking a row lists every session it groups, in its
 * directory or any below it. `all` offers the row that lists every
 * project. */
export function ProjectTree({ all = true }: { all?: boolean }) {
  const machines = useApp(useShallow((state) => remoteMachines(state).map((node) => node.id)))
  const tree = useProjectPins()
  return (
    <div ref={tree}>
      <MachineProjects node={SELF_NODE} alone={machines.length === 0} all={all} />
      {machines.map((node) => (
        <MachineProjects key={node} node={node} alone={false} all={all} />
      ))}
    </div>
  )
}
