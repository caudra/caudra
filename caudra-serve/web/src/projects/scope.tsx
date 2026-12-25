import type { Ref } from "react"
import { ArrowLeftIcon, ChevronDownIcon, FolderIcon, GitGraphIcon, HouseIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { HOME_TAB } from "@/center/model"
import { Tipped } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { useSidebar } from "#web/components/ui/sidebar"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { MachineMark } from "#web/nodes/machine-mark"
import { groupProject, placeLabel, PLACE_SEPARATOR, projectGroup, worktreeGroup, worktreeName, type Project, type Worktree } from "@/projects/api"
import { ALL_PROJECTS } from "#web/projects/project-tree"
import { usePanel } from "#web/router"
import { ActivityMark, activityLabel } from "#web/sessions/activity-mark"
import { activity, type Activity } from "@/sessions/organization"
import { Glyph } from "#web/sessions/session-row"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { pickedName } from "@/spaces/place"
import { inPickedSpace } from "@/spaces/scope"
import { everyProject, machineReachable, nodeLabel, projectsOf, useApp } from "@/store"
import { useOpenInTab } from "#web/workbench/open"
import { worktreeRefOf } from "#web/workbench/use-worktree"

export const SCOPE = "Sessions of"
export const ELSEWHERE = "Elsewhere: "
const GRAPH = "Graph"
const CHOOSE_WORKTREE = "Choose a worktree"
export const NO_WORKTREES = "Add a Git project to open Graph."

function GraphItems({ project, open }: { project: Project; open: (tree: Worktree) => void }) {
  const node = nodeOf(project)
  const machine = useApp(state => node === SELF_NODE ? null : nodeLabel(state, node))
  const reachable = useApp(state => state.connection === "online" && machineReachable(state, node))
  return project.worktrees?.map(tree => (
    <DropdownMenuItem key={tree.id} disabled={!reachable} onSelect={() => open(tree)} className="flex-col items-start gap-0" data-testid="graph-worktree">
      <span className="max-w-full break-all">{project.name}{PLACE_SEPARATOR}{worktreeName(tree)}</span>
      <span className="flex max-w-full items-center gap-1 text-xs text-muted-foreground" title={tree.root}>
        {machine && <MachineMark node={node} />}
        <span className="truncate">{!reachable && "Offline · "}{machine && `${machine} · `}{tree.root}</span>
      </span>
    </DropdownMenuItem>
  ))
}

function GraphChoices({ project, open }: { project: Project | null | undefined; open: (tree: Worktree) => void }) {
  const projects = useApp(useShallow(state => project === null ? everyProject(state) : project ? [project] : []))
  const loading = useApp(state => projectsOf(state, nodeOf(state.group)) === null)
  const error = useApp(state => nodeOf(state.group) === SELF_NODE ? state.projectsError : null)
  if (!projects.some(row => row.worktrees?.length)) {
    const empty = project === null ? NO_WORKTREES : "No worktrees in this project."
    return <DropdownMenuLabel role="status">{error ?? (loading ? "Listing projects…" : empty)}</DropdownMenuLabel>
  }
  return (
    <>
      <DropdownMenuLabel>{CHOOSE_WORKTREE}</DropdownMenuLabel>
      {projects.map(row => <GraphItems key={projectGroup(row).sessions} project={row} open={open} />)}
    </>
  )
}

function useElsewhere(): Activity {
  const listed = useApp((state) => state.listed) ?? NOT_LISTED
  const outside = useActiveOutside(listed)
  return useApp(
    useShallow((state) => activity(state, outside.filter((session) => state.group !== null || !inPickedSpace(state, session)).map((session) => session.id)))
  )
}

export function Scope({ rail, switcher, projectsId, browsing, toggle }: {
  rail: boolean
  switcher: Ref<HTMLButtonElement>
  projectsId: string
  browsing: boolean
  toggle: () => void
}) {
  const { setOpenMobile } = useSidebar()
  const openInTab = useOpenInTab()
  const group = useApp(state => state.group)
  const node = nodeOf(group)
  const projects = useApp(state => projectsOf(state, node)) ?? []
  const machine = useApp(state => node === SELF_NODE ? null : nodeLabel(state, node))
  const reachable = useApp(state => state.connection === "online" && machineReachable(state, node))
  const project = group && groupProject(group, projects)
  const trees = project?.worktrees ?? []
  const projectWide = project && projectGroup(project).sessions === group?.sessions && trees.length > 1
  const tree = trees.find(tree => worktreeGroup(tree).sessions === group?.sessions)
    ?? (trees.length === 1 && trees[0]?.root === group?.root ? trees[0] : undefined)
  const space = useApp(pickedName)
  const label = !group ? (space ?? ALL_PROJECTS) : projectWide ? project.name : placeLabel(group.root, projects)
  const elsewhere = useElsewhere()
  const elsewhereLabel = activityLabel(elsewhere)
  const said = `${SCOPE} ${label}${machine === null ? "" : ` on ${machine}`}${elsewhereLabel && `. ${ELSEWHERE}${elsewhereLabel}`}`
  const openGraph = (target: Worktree) => {
    openInTab.graph(worktreeRefOf(target))
    setOpenMobile(false)
  }
  const graphButton = (
    <Button
      variant="ghost"
      size={rail ? "icon-sm" : "sm"}
      className={rail ? undefined : "px-1 pointer-coarse:min-h-10"}
      disabled={!reachable}
      data-testid="scope-graph"
      aria-label={GRAPH}
      title={rail ? GRAPH : `Graph: ${label}`}
      onClick={tree ? () => openGraph(tree) : undefined}
    >
      <GitGraphIcon className={rail ? undefined : "hidden @[14rem]:block"} />{!rail && GRAPH}
    </Button>
  )
  const graph = tree ? graphButton : (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>{graphButton}</DropdownMenuTrigger>
      <DropdownMenuContent side={rail ? "right" : "bottom"} collisionPadding={8} className="w-72 max-w-[calc(100vw-1rem)]">
        <GraphChoices project={project} open={openGraph} />
      </DropdownMenuContent>
    </DropdownMenu>
  )
  if (rail) return (
    <>
      {graph}
      <Tipped tip={said} side="right">
        <Button variant="ghost" size="icon-sm" aria-label={`Show projects. ${said}`} data-testid="scope" onClick={toggle}>
          <span className="relative flex">
            <FolderIcon aria-hidden />
            {elsewhere.pill !== null && (
              <span
                aria-hidden
                className="absolute -right-1.5 -bottom-1.5 flex rounded-full bg-sidebar [&_svg]:size-3!"
                data-testid="scope-elsewhere"
                data-attention={elsewhere.pill}
              >
                <Glyph pill={elsewhere.pill} pinned={false} />
              </span>
            )}
          </span>
        </Button>
      </Tipped>
    </>
  )
  const action = browsing ? "Back to sessions" : "Switch project or worktree"
  return (
    <div className="@container flex shrink-0 items-center gap-1 px-2 py-1" data-testid="active-scope">
      <Button ref={switcher} autoFocus={browsing} variant={browsing ? "ghost" : "outline"} className="min-w-0 flex-1 justify-start gap-1.5 px-2 font-semibold pointer-coarse:h-11"
        data-testid="scope-switcher" aria-label={`${action}. ${said}`} title={`${action}. ${said}`} aria-controls={projectsId} aria-expanded={browsing}
        onClick={toggle} onKeyDown={event => {
          if (event.key !== (browsing ? "ArrowRight" : "ArrowLeft")) return
          event.preventDefault()
          toggle()
        }}>
        {browsing ? <><ArrowLeftIcon /><span className="truncate">Sessions</span></> : <span className="truncate" data-testid={group || space ? "scope-label" : undefined}>{label}</span>}
        {machine && <><MachineMark node={node} /><span className="max-w-1/3 shrink-0 truncate text-xs font-normal text-muted-foreground">{machine}</span></>}
        <ActivityMark activity={elsewhere} prefix={ELSEWHERE} />
        {!browsing && <ChevronDownIcon className="ml-auto size-3.5 text-muted-foreground" />}
      </Button>
      {graph}
    </div>
  )
}

export function Overview() {
  const { isMobile, setOpenMobile } = useSidebar()
  const { setPanel } = usePanel()
  const focusTab = useApp(state => state.focusCenterTab)
  const overview = () => {
    focusTab(HOME_TAB)
    if (isMobile) setPanel("chat")
    setOpenMobile(false)
  }
  return (
    <Tipped tip="Overview" side="top">
      <Button variant="ghost" size="icon-sm" aria-label="Overview" className="pointer-coarse:size-11" onClick={overview} data-testid="scope-overview"><HouseIcon /></Button>
    </Tipped>
  )
}
