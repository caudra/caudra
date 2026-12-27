import { LayersIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { SidebarGroup, SidebarGroupContent, SidebarGroupLabel, SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "#web/components/ui/sidebar"
import { usePick } from "#web/projects/project-tree"
import { ActivityMark } from "#web/sessions/activity-mark"
import { activity } from "@/sessions/organization"
import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { divided, within } from "@/spaces/model"
import { sessionSpace } from "@/spaces/scope"
import { spaceLabel, SPACES } from "@/spaces/text"
import { useApp } from "@/store"

function SpaceRow({ view, space }: { view: SpacesView; space: SpaceView }) {
  const picked = useApp((state) => state.space === space.id)
  const pick = usePick()
  const held = within(view, space.id)
  const mark = useApp(useShallow((state) => activity(state, Object.keys(state.statuses).filter((id) => held.has(sessionSpace(state, { id }) ?? "")))))
  return (
    <SidebarMenuButton isActive={picked} aria-current={picked || undefined} onClick={() => pick(null, space.id)} title={space.path} className="gap-1.5 px-1.5 pointer-coarse:h-10" data-testid="switcher-space" data-space={space.id}>
      <LayersIcon />
      <span className="truncate">{spaceLabel(view, space.id)}</span>
      <ActivityMark activity={mark} />
    </SidebarMenuButton>
  )
}

/** The spaces in `parent`, each with the list of those in it, so a screen reader tells their depth too. */
function SpaceList({ view, parent }: { view: SpacesView; parent: SpaceId }) {
  const spaces = view.spaces.filter((space) => space.parent === parent)
  if (spaces.length === 0) return null
  return (
    <SidebarMenu className={parent === ALL_SPACES ? undefined : "pl-4"}>
      {spaces.map((space) => (
        <SidebarMenuItem key={space.id}>
          <SpaceRow view={view} space={space} />
          <SpaceList view={view} parent={space.id} />
        </SidebarMenuItem>
      ))}
    </SidebarMenu>
  )
}

/** The spaces whose sessions the sidebar can list, while there is one besides General. */
export function SpaceRows() {
  const view = useApp((state) => state.spaces)
  if (view === null || !divided(view)) return null
  return (
    <SidebarGroup data-testid="switcher-spaces">
      <SidebarGroupLabel>{SPACES}</SidebarGroupLabel>
      <SidebarGroupContent>
        <SpaceList view={view} parent={ALL_SPACES} />
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
