import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
} from "@/components/ui/sidebar"
import { serverVersion } from "@/lib/server-status"
import { useApp } from "@/store"

/** Each group would list the open session or its project, so neither says
 * it is empty while a session is open. */
const GROUPS = [
  { label: "Projects", empty: "No projects yet." },
  { label: "Sessions", empty: "No sessions yet." },
]

export function AppSidebar() {
  const version = useApp(serverVersion)
  const sessionOpen = useApp((state) => state.activeSessionId !== null)
  return (
    <Sidebar>
      <SidebarHeader className="px-4 py-3 text-sm font-semibold">
        Caudra
      </SidebarHeader>
      <SidebarContent>
        {GROUPS.map(({ label, empty }) => (
          <SidebarGroup key={label}>
            <SidebarGroupLabel>{label}</SidebarGroupLabel>
            <SidebarGroupContent className="px-2 text-xs text-muted-foreground">
              {!sessionOpen && empty}
            </SidebarGroupContent>
          </SidebarGroup>
        ))}
      </SidebarContent>
      <SidebarFooter
        className="px-4 py-3 text-xs text-muted-foreground"
        data-testid="server-version"
      >
        {version}
      </SidebarFooter>
    </Sidebar>
  )
}
