import { createContext } from "react"
import { BellIcon, BlocksIcon, BrainIcon, ChartColumnIcon, CpuIcon, FolderGitIcon, KeyRoundIcon, LayersIcon, LibraryBigIcon, MessagesSquareIcon, MonitorIcon, MonitorSmartphoneIcon, NetworkIcon, PlugIcon, RadioTowerIcon, ServerCogIcon, VariableIcon } from "lucide-react"

import { MESSAGING } from "#web/messaging/search"
import { SPACES_PAGE } from "#web/spaces/search"
import { COMPUTERS_TITLE } from "@/computers/text"
import { ENV_TITLE } from "@/env/text"
import { PROJECTS_TITLE } from "@/hub-projects/text"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { LIBRARY_TITLE } from "@/library/text"
import { MCP_SERVERS } from "@/mcp-servers/text"
import { MEMORY_TITLE } from "@/memory/text"
import { PROVIDERS } from "@/providers/text"
import { SESSION_HOSTS } from "@/sessions/hosts"
import { SPACES } from "@/spaces/text"
import { spaceAddress } from "#web/spaces/space-pages"

const SESSION_HOSTS_PAGE = "session-hosts"
export const PREFERENCES = "Preferences"
export const MANAGE = "Manage"
export const NOTIFICATIONS = "Notifications"
export const WORKSPACE = "Workspace"
export const THIS_BROWSER = "This browser"
export const HUB = "Hub"
export const FLEET = "Across nodes"
export type SettingsPanel = "preferences" | "manage"
export const SettingsNavigation = createContext<((panel: SettingsPanel) => void) | null>(null)

export const FLEET_PAGES = [
  { id: "nodes", to: "/nodes", label: "Nodes", icon: NetworkIcon, group: FLEET, aliases: "machines pairing remote node settings" },
  { id: "usage", to: "/usage", label: "Usage", icon: ChartColumnIcon, group: FLEET, aliases: "cost tokens spending" },
  { id: "spaces", to: SPACES_PAGE, label: SPACES, icon: LayersIcon, group: HUB, aliases: "limits budget pause isolation" },
  { id: "providers", to: "/hub/providers", label: PROVIDERS, icon: KeyRoundIcon, group: HUB, aliases: "accounts models endpoints" },
  { id: "mcp", to: "/hub/mcp", label: MCP_SERVERS, icon: ServerCogIcon, group: HUB, aliases: "tools" },
  { id: "env", to: "/hub/env", label: ENV_TITLE, icon: VariableIcon, group: HUB, aliases: "environment variables" },
  { id: "library", to: "/hub/library", label: LIBRARY_TITLE, icon: LibraryBigIcon, group: HUB, aliases: "library" },
  { id: "memory", to: "/hub/memory", label: MEMORY_TITLE, icon: BrainIcon, group: HUB, aliases: "collections notes" },
  { id: "projects", to: "/hub/projects", label: PROJECTS_TITLE, icon: FolderGitIcon, group: HUB, aliases: "repositories worktrees" },
  { id: "devices", to: "/hub/devices", label: "Devices", icon: MonitorSmartphoneIcon, group: HUB, aliases: "pair browsers access" },
  { id: "integrations", to: "/hub/integrations", label: "Integrations", icon: PlugIcon, group: HUB, aliases: "connections services" },
  { id: "connect", to: "/hub/connect", label: CONNECT_INTERFACE, icon: RadioTowerIcon, group: HUB, aliases: "interfaces" },
  { id: SESSION_HOSTS_PAGE, to: "/hub/session-hosts", label: SESSION_HOSTS, icon: CpuIcon, group: HUB, aliases: "processes holders restart upgrade build" },
  { id: "push", to: "/hub/push", label: NOTIFICATIONS, icon: BellIcon, group: THIS_BROWSER, aliases: "push alerts preferences" },
  { id: "messaging", to: "/hub/messaging", label: MESSAGING, icon: MessagesSquareIcon, group: WORKSPACE, aliases: "messages mail" },
  { id: "apps", to: "/hub/apps", label: "Apps", icon: BlocksIcon, group: WORKSPACE, aliases: "applications" },
  { id: "computers", to: "/hub/computers", label: COMPUTERS_TITLE, icon: MonitorIcon, group: WORKSPACE, aliases: "microvms sandboxes virtual machines desktops" },
] as const
export type FleetAddress = typeof FLEET_PAGES[number]["to"]
type FleetPage = typeof FLEET_PAGES[number]

/** The pages the page list of the settings leaves out, as the sidebar has them for each space. */
export const isSpacePage = ({ to }: FleetPage) => to === SPACES_PAGE || spaceAddress(to) !== null

/** The pages the server offers now: Session hosts only while it runs them, or some still run. */
export function shownFleetPages(hosts: boolean): readonly FleetPage[] {
  return hosts ? FLEET_PAGES : FLEET_PAGES.filter((page) => page.id !== SESSION_HOSTS_PAGE)
}
