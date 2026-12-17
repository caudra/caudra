import { FolderIcon, GitGraphIcon, HouseIcon, MessageSquarePlusIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { HOME_TAB } from "@/center/model"
import { Tipped } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { useSidebar } from "#web/components/ui/sidebar"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { groupProject, placeLabel, projectGroup, worktreeGroup } from "@/projects/api"
import { ALL_PROJECTS } from "#web/projects/project-tree"
import { usePanel } from "#web/router"
import { ActivityMark, activityLabel } from "#web/sessions/activity-mark"
import { activity, type Activity } from "@/sessions/organization"
import { Glyph } from "#web/sessions/session-row"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { machineReachable, nodeLabel, projectsOf, useApp } from "@/store"
import { useOpenInTab } from "#web/workbench/open"
import { worktreeRefOf } from "#web/workbench/use-worktree"

export const SCOPE = "Sessions of"
export const ELSEWHERE = "Elsewhere: "

function useElsewhere(): Activity {
  const listed = useApp((state) => state.listed) ?? NOT_LISTED
  const outside = useActiveOutside(listed)
  return useApp(
    useShallow((state) => activity(state, state.group === null ? [] : outside.map((session) => session.id)))
  )
}

export function Scope({ rail, expand }: { rail: boolean; expand: () => void }) {
  const { isMobile, setOpenMobile } = useSidebar()
  const { setPanel } = usePanel()
  const openInTab = useOpenInTab()
  const focusTab = useApp(state => state.focusCenterTab)
  const chatIn = useApp(state => state.chatIn)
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
  const label = !group ? ALL_PROJECTS : projectWide ? project.name : placeLabel(group.root, projects)
  const elsewhere = useElsewhere()
  const elsewhereLabel = activityLabel(elsewhere)
  const said = `${SCOPE} ${label}${machine === null ? "" : ` on ${machine}`}${elsewhereLabel && `. ${ELSEWHERE}${elsewhereLabel}`}`
  if (rail) return (
    <Tipped tip={said} side="right">
      <Button variant="ghost" size="icon-sm" aria-label={`Show projects. ${said}`} data-testid="scope" onClick={expand}>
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
  )
  const overview = () => {
    focusTab(HOME_TAB)
    if (isMobile) setPanel("chat")
    setOpenMobile(false)
  }
  return (
    <section aria-label={said} className="@container shrink-0 border-t px-2 py-1" data-testid="active-scope">
      <div className="flex min-h-7 items-center gap-1.5 px-1 text-sm font-medium" title={said}>
        <span className="min-w-0 flex-1 truncate" data-testid="scope-label">{label}</span>
        {machine && <span className="max-w-1/3 truncate text-xs text-muted-foreground">{machine}</span>}
        <ActivityMark activity={elsewhere} prefix={ELSEWHERE} />
        {!group && <Button variant="ghost" size="sm" onClick={overview} data-testid="scope-overview">Overview</Button>}
      </div>
      {group && (
        <div className="flex items-center justify-between">
          <Button variant="ghost" size="sm" className="px-1 pointer-coarse:min-h-10" disabled={!reachable} onClick={() => void chatIn(group)} data-testid="scope-new-chat">
            <MessageSquarePlusIcon className="hidden @[12rem]:block" />New chat
          </Button>
          {tree && (
            <Button variant="ghost" size="sm" className="px-1 pointer-coarse:min-h-10" disabled={!reachable} data-testid="scope-graph" onClick={() => {
              openInTab.graph(worktreeRefOf(tree))
              setOpenMobile(false)
            }}>
              <GitGraphIcon className="hidden @[12rem]:block" />Graph
            </Button>
          )}
          <Button variant="ghost" size="sm" aria-label="Overview" title="Overview" className="px-1 pointer-coarse:min-h-10" onClick={overview} data-testid="scope-overview">
            <HouseIcon /><span className="hidden @[16rem]:inline">Overview</span>
          </Button>
        </div>
      )}
    </section>
  )
}
