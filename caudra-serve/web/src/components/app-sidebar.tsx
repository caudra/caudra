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
import { useShell } from "@/store"

const GROUPS = [
  { label: "Projects", empty: "No projects yet." },
  { label: "Sessions", empty: "No sessions yet." },
]

export function AppSidebar() {
  const version = useShell(serverVersion)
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
              {empty}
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
