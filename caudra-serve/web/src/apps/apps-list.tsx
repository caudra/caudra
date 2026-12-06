import { AppWindowIcon } from "lucide-react"

import { SidebarGroup, SidebarGroupLabel, SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "#web/components/ui/sidebar"
import { useApp } from "@/store"

export const APPS = "Apps"

/** The apps with a UI, each opening it in a tab; nothing while the server runs none. */
export function AppsList() {
  const listing = useApp((state) => state.appsListing)
  const open = useApp((state) => state.openCenterTab)
  const apps = listing?.kind === "listed" ? listing.apps.filter((app) => app.ui) : []
  if (apps.length === 0) return null
  return (
    <SidebarGroup className="max-h-48 overflow-y-auto" data-testid="apps-list">
      <SidebarGroupLabel>{APPS}</SidebarGroupLabel>
      <SidebarMenu>
        {apps.map((app) => (
          <SidebarMenuItem key={app.name}>
            <SidebarMenuButton size="sm" title={app.description} onClick={() => open({ kind: "app", app: app.name }, { focus: true })} data-testid="apps-list-item">
              <AppWindowIcon />
              <span>{app.name}</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
        ))}
      </SidebarMenu>
    </SidebarGroup>
  )
}
