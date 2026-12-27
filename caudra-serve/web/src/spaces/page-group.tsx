import { useState } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"
import { ChevronDownIcon } from "lucide-react"

import { AttentionMark, useAttention } from "#web/attention/context"
import { Tipped } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem, useSidebar } from "#web/components/ui/sidebar"
import { WORKSPACE } from "#web/fleet/navigation"
import { SHELF_CLOSED, SHELF_KEY, SHELF_OPEN } from "#web/sessions/shelves"
import { useHeld } from "#web/spaces/page-scope"
import { NEARLY_SPENT } from "#web/spaces/space-tree"
import { pageAddress, SPACE_PAGES, useSpaceAddress, type SpacePage, type SpacePageId } from "#web/spaces/space-pages"
import { ALL_SPACES } from "@/spaces/api"
import { divided, spaceOf, spentShare } from "@/spaces/model"
import { spentShort } from "@/spaces/text"
import { useApp } from "@/store"

const IN_THIS_SPACE = "In this space"
const IN_ALL_SPACES = "In all spaces"
const FOLD_KEY = `${SHELF_KEY}space-pages`
const OF = " of "

/** What the shown space spent, of its budget where it has one. A narrow sidebar keeps the name of the page whole and
 * drops the budget first, then the amount. */
function Spend() {
  const space = useApp(({ spaces, space }) => (spaces === null ? undefined : spaceOf(spaces, space ?? ALL_SPACES)))
  if (space === undefined) return null
  const near = (spentShare(space) ?? 0) >= NEARLY_SPENT
  const [spent, budget] = spentShort(space).split(OF)
  return (
    <span className={cn("ml-auto hidden shrink-0 text-xs font-normal tabular-nums @min-[13.75rem]:inline", near ? "font-medium text-amber-700 dark:text-amber-400" : "text-muted-foreground")} data-testid="page-spend">
      {spent}
      {budget !== undefined && <span className="hidden @min-[16.25rem]:inline">{OF}{budget}</span>}
    </span>
  )
}

/** Marks a page once something it lists asks the user to open it. */
function PageMark({ id }: { id: SpacePageId }) {
  const { space, shows } = useHeld("sidebar")
  const failing = useAttention().groups.flatMap(({ items }) => items).find((issue) => issue.kind === "app" && shows("app", issue.name))
  if (id === "agents") return <AttentionMark path="messaging" compact />
  if (id !== "apps" || failing?.kind !== "app") return null
  return <AttentionMark path={space === null ? "apps" : `app:${failing.name}`} compact />
}

function PageLink({ page: { id, label, icon: Icon }, to, current, rail }: { page: SpacePage; to: string; current: boolean; rail: boolean }) {
  const { setOpenMobile } = useSidebar()
  if (rail) {
    return (
      <Tipped tip={label} side="right">
        <Button asChild variant="ghost" size="icon-sm" className="aria-[current=page]:bg-sidebar-accent">
          <Link to={to} aria-label={label} aria-current={current ? "page" : undefined} data-testid={`space-page-${id}`}><Icon aria-hidden /></Link>
        </Button>
      </Tipped>
    )
  }
  return (
    <SidebarMenuItem>
      <SidebarMenuButton asChild size="sm" isActive={current} className="text-sm pointer-coarse:h-10">
        <Link to={to} aria-current={current ? "page" : undefined} onClick={() => setOpenMobile(false)} data-testid={`space-page-${id}`}>
          <Icon aria-hidden />
          <span className="truncate">{label}</span>
          {id === "limits" && <Spend />}
          <span className="ml-auto flex shrink-0 empty:hidden"><PageMark id={id} /></span>
        </Link>
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

/** The pages of the picked space, or of every space while none is picked. */
export function PageGroup({ rail }: { rail: boolean }) {
  const several = useApp((state) => state.spaces !== null && divided(state.spaces))
  const space = useApp((state) => state.space)
  const shown = useSpaceAddress()?.page?.id
  const [open, setOpen] = useState(() => localStorage.getItem(FOLD_KEY) !== SHELF_CLOSED)
  const heading = !several ? WORKSPACE : space === null ? IN_ALL_SPACES : IN_THIS_SPACE
  const links = SPACE_PAGES.map((page) => <PageLink key={page.id} page={page} to={pageAddress(page, space)} current={page.id === shown} rail={rail} />)
  if (rail) return <nav aria-label={heading} className="mx-2 flex flex-col items-center gap-0.5 border-t py-1">{links}</nav>
  return (
    <nav aria-label={heading} className="px-2 pb-1" data-testid="space-pages">
      <button
        type="button"
        aria-expanded={open}
        className="flex min-h-7 w-full items-center gap-1 rounded-md px-2 text-left text-xs font-medium text-sidebar-foreground pointer-coarse:min-h-11"
        onClick={() => {
          localStorage.setItem(FOLD_KEY, open ? SHELF_CLOSED : SHELF_OPEN)
          setOpen(!open)
        }}
        data-testid="space-pages-fold"
      >
        <ChevronDownIcon aria-hidden className={cn("size-3.5 text-muted-foreground", !open && "-rotate-90")} />
        {heading}
      </button>
      {open && <SidebarMenu className="@container gap-0">{links}</SidebarMenu>}
    </nav>
  )
}
