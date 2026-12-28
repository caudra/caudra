import { LayersIcon } from "lucide-react"

import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { pathText, treeOrder } from "#web/spaces/switch"
import type { Project } from "@/projects/api"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"

const SPACE = "Space"

/** The spaces a chat in the folder of `project` may open in, its home first. A folder without a project goes with every space. */
export const spacesFor = (view: SpacesView | null, project: Project | undefined): SpaceId[] =>
  view === null || !divided(view) ? [] : project ? (project.spaces ?? [GENERAL]) : treeOrder(view).map(({ id }) => id)

/** The space a new chat opens in: only its name where the folder leaves no choice. */
export function SpaceChoice({ view, options, value, disabled, choose }: {
  view: SpacesView
  options: SpaceId[]
  value: SpaceId
  disabled: boolean
  choose: (space: SpaceId) => void
}) {
  const nameOf = (id: SpaceId) => {
    const space = spaceOf(view, id)
    return space ? pathText(view, space) : id
  }
  if (options.length < 2) {
    return (
      <span className="flex h-7 max-w-full min-w-0 items-center gap-1.5 px-2 text-[0.8rem] font-medium text-muted-foreground pointer-coarse:min-h-11" data-testid="starter-space">
        <LayersIcon aria-hidden className="size-3.5 shrink-0" />
        <span className="sr-only">{SPACE}</span>
        <span className="truncate">{nameOf(value)}</span>
      </span>
    )
  }
  return (
    <Select value={value} disabled={disabled} onValueChange={choose}>
      <SelectTrigger
        size="sm"
        className="max-w-full min-w-0 border-transparent bg-transparent px-2 text-[0.8rem] font-medium text-muted-foreground hover:bg-muted hover:text-foreground aria-expanded:bg-muted aria-expanded:text-foreground dark:bg-transparent dark:hover:bg-muted/50 pointer-coarse:min-h-11 [&_svg]:size-3.5!"
        aria-label={SPACE}
        title={`${SPACE}: ${nameOf(value)}`}
        data-testid="starter-space"
      >
        <LayersIcon aria-hidden />
        <SelectValue>{nameOf(value)}</SelectValue>
      </SelectTrigger>
      <SelectContent position="popper" align="start">
        {options.map((id) => (
          <SelectItem key={id} value={id}>
            {nameOf(id)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
