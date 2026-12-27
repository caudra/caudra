import { useRouterState } from "@tanstack/react-router"
import { BlocksIcon, BrainIcon, GaugeIcon, HistoryIcon, KeyRoundIcon, MessagesSquareIcon, MonitorIcon, type LucideIcon } from "lucide-react"

import { ALL_SPACES, type SpaceId, type SpaceView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import { useApp } from "@/store"

export type SpacePageId = "memory" | "agents" | "computers" | "apps" | "secrets" | "limits" | "activity"
export interface SpacePage {
  id: SpacePageId
  label: string
  icon: LucideIcon
  /** The page that lists the things of every space, where it has an address of its own. */
  everything?: string
}

/** The pages each space has, in the order the sidebar lists them. */
export const SPACE_PAGES: SpacePage[] = [
  { id: "memory", label: "Memory", icon: BrainIcon, everything: "/hub/memory" },
  { id: "agents", label: "Agents and topics", icon: MessagesSquareIcon, everything: "/hub/messaging" },
  { id: "computers", label: "Computers", icon: MonitorIcon, everything: "/hub/computers" },
  { id: "apps", label: "Apps", icon: BlocksIcon, everything: "/hub/apps" },
  { id: "secrets", label: "Secrets", icon: KeyRoundIcon, everything: "/hub/secrets" },
  { id: "limits", label: "Limits and budget", icon: GaugeIcon },
  { id: "activity", label: "Activity", icon: HistoryIcon },
]
export const OVERVIEW = "/spaces"
export const OVERVIEW_NAME = "Spaces"

/** What an address shows: a page of one space, of all of them (`space` is null), or the overview of the spaces (`page` is null). */
export interface SpaceAddress {
  page: SpacePage | null
  space: SpaceId | null
  /** False on the page of one thing, such as a note or a computer. */
  list: boolean
}

export function spaceAddress(pathname: string): SpaceAddress | null {
  const [, root, space, page] = pathname.split("/")
  if (root === "spaces") {
    if (space === undefined || space === "") return { page: null, space: null, list: true }
    return { page: SPACE_PAGES.find(({ id }) => id === page) ?? null, space: space === ALL_SPACES ? null : space, list: true }
  }
  const everything = SPACE_PAGES.find((entry) => entry.everything !== undefined && (pathname === entry.everything || pathname.startsWith(`${entry.everything}/`)))
  return everything === undefined ? null : { page: everything, space: null, list: pathname === everything.everything }
}

/** Where `page` shows the things of `space`, or of every space for null. */
export const pageAddress = (page: SpacePage, space: SpaceId | null): string =>
  space === null ? (page.everything ?? `${OVERVIEW}/${ALL_SPACES}/${page.id}`) : `${OVERVIEW}/${space}/${page.id}`
/** Which list is open on a page with several, which stays when the page shows another space. */
export function openList<View, Tab>({ page, space }: SpaceAddress, { view, tab }: { view?: View; tab?: Tab }): { view?: View | "participants"; tab?: Tab } {
  if (page?.id === "memory") return { tab }
  return page?.id === "agents" ? { view: view ?? (space === null ? undefined : "participants") } : {}
}
export const pageNamed = (id: SpacePageId): SpacePage => SPACE_PAGES.find((page) => page.id === id)!

/** What shows now, which is the page that is left until the one at a new address has loaded. */
export function useSpaceAddress(): SpaceAddress | null {
  return useRouterState({ select: ({ matches, location }) => spaceAddress(matches.at(-1)?.pathname ?? location.pathname), structuralSharing: true })
}

/** Whether a page covers the chats. The sidebar marks the page then, and no chat. */
export const usePageShown = (): boolean => useSpaceAddress() !== null

/** The space whose things the page shows. Null on a page of every space, and while there is only General. */
export function usePageSpace(): SpaceView | null {
  const space = useSpaceAddress()?.space ?? null
  return useApp(({ spaces }) => (space === null || spaces === null || !divided(spaces) ? null : (spaceOf(spaces, space) ?? null)))
}

/** The picked space, or null for every space, which is so too while there is only General. */
export const usePickedSpace = (): SpaceId | null => useApp(({ spaces, space }) => (spaces !== null && divided(spaces) ? space : null))

/** Where a link to the page `id` leads: the things of the picked space, or of every space while none is picked. */
export const usePageAddress = (id: SpacePageId): string => pageAddress(pageNamed(id), usePickedSpace())
