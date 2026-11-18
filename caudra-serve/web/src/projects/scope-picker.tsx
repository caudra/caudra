import { ChevronsUpDownIcon, FolderIcon } from "lucide-react"
import { useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { Tipped } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverBody, PopoverContent, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { PickedContext } from "#web/projects/jump"
import { ALL_PROJECTS, ProjectTree } from "#web/projects/project-tree"
import { ActivityMark, activityLabel } from "#web/sessions/activity-mark"
import { activity, type Activity } from "@/sessions/organization"
import { Glyph } from "#web/sessions/session-row"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { nodeLabel, projectsOf, useApp, type AppState } from "@/store"

export const SCOPE = "Sessions of"
export const ELSEWHERE = "Elsewhere: "

/** The project or worktree whose sessions list, and its branch. */
export function scopeLabel(state: AppState): string {
  const { group } = state
  return group === null ? ALL_PROJECTS : placeLabel(group.root, projectsOf(state, nodeOf(group)) ?? [])
}

/** What the sessions outside the picked row that need the user or work
 * do together, or nothing while every project lists. */
function useElsewhere(): Activity {
  const listed = useApp((state) => state.listed) ?? NOT_LISTED
  const outside = useActiveOutside(listed)
  return useApp(
    useShallow((state) => activity(state, state.group === null ? [] : outside.map((session) => session.id)))
  )
}

/** Names whose sessions list, and what works or waits elsewhere, and opens
 * every machine's projects and worktrees to pick another. `iconOnly`, on
 * the collapsed sidebar's rail, it is a folder with the mark of what waits
 * elsewhere, and says the rest in its tip. */
export function ScopePicker({ iconOnly = false }: { iconOnly?: boolean }) {
  const [open, setOpen] = useState(false)
  const label = useApp(scopeLabel)
  const elsewhere = useElsewhere()
  const elsewhereLabel = activityLabel(elsewhere)
  const machine = useApp((state) =>
    state.group !== null && nodeOf(state.group) !== SELF_NODE ? nodeLabel(state, nodeOf(state.group)) : null
  )
  const said = `${SCOPE} ${label}${machine === null ? "" : ` on ${machine}`}${elsewhereLabel && `. ${ELSEWHERE}${elsewhereLabel}`}`
  return (
    <Popover open={open} onOpenChange={setOpen}>
      {iconOnly ? (
        <Tipped tip={said} side="right">
          <PopoverTrigger asChild>
            <Button variant="ghost" size="icon-sm" aria-label={said} data-testid="scope">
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
          </PopoverTrigger>
        </Tipped>
      ) : (
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label={said}
            className="flex h-8 w-full min-w-0 items-center gap-2 rounded-md border bg-background px-2 text-sm ring-sidebar-ring outline-hidden hover:bg-sidebar-accent focus-visible:ring-2 aria-expanded:bg-sidebar-accent"
            data-testid="scope"
          >
            <FolderIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1 truncate text-left" data-testid="scope-label">
              {label}
            </span>
            <ActivityMark activity={elsewhere} prefix={ELSEWHERE} />
            {machine !== null && <span className="max-w-1/3 shrink-0 truncate text-xs text-muted-foreground">{machine}</span>}
            <ChevronsUpDownIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          </button>
        </PopoverTrigger>
      )}
      <PopoverContent
        align="start"
        side={iconOnly ? "right" : "bottom"}
        showCloseButton
        className="w-80 max-w-[calc(100vw-1rem)] gap-0 bg-sidebar p-0 text-sidebar-foreground"
        data-testid="scope-projects"
      >
        <PopoverHeader className="m-2.5"><PopoverTitle>Projects</PopoverTitle></PopoverHeader>
        <PopoverBody className="m-0 p-0">
          <PickedContext.Provider value={() => setOpen(false)}>
            <ProjectTree />
          </PickedContext.Provider>
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}
