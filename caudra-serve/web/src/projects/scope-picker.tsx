import { ChevronsUpDownIcon, FolderIcon } from "lucide-react"
import { useState } from "react"

import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { PickedContext } from "@/projects/jump"
import { ALL_PROJECTS, ProjectTree } from "@/projects/project-tree"
import { nodeLabel, projectsOf, useApp, type AppState } from "@/store"

export const SCOPE = "Sessions of"

/** The project or worktree whose sessions list, and its branch. */
export function scopeLabel(state: AppState): string {
  const { group } = state
  return group === null ? ALL_PROJECTS : placeLabel(group.root, projectsOf(state, nodeOf(group)) ?? [])
}

/** Names whose sessions list, and opens every machine's projects and
 * worktrees to pick another. */
export function ScopePicker() {
  const [open, setOpen] = useState(false)
  const label = useApp(scopeLabel)
  const machine = useApp((state) =>
    state.group !== null && nodeOf(state.group) !== SELF_NODE ? nodeLabel(state, nodeOf(state.group)) : null
  )
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={`${SCOPE} ${label}`}
          className="flex h-8 w-full min-w-0 items-center gap-2 rounded-md border bg-background px-2 text-sm ring-sidebar-ring outline-hidden hover:bg-sidebar-accent focus-visible:ring-2 aria-expanded:bg-sidebar-accent"
          data-testid="scope"
        >
          <FolderIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <span className="min-w-0 flex-1 truncate text-left" data-testid="scope-label">
            {label}
          </span>
          {machine !== null && <span className="max-w-1/3 shrink-0 truncate text-xs text-muted-foreground">{machine}</span>}
          <ChevronsUpDownIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        </button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        className="max-h-(--radix-popover-content-available-height) w-80 max-w-[calc(100vw-1rem)] gap-0 overflow-y-auto bg-sidebar p-0 text-sidebar-foreground"
        data-testid="scope-projects"
      >
        <PickedContext.Provider value={() => setOpen(false)}>
          <ProjectTree />
        </PickedContext.Provider>
      </PopoverContent>
    </Popover>
  )
}
