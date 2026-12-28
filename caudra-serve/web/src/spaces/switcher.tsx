import { useEffect, useId, useRef, useState, type ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, ChevronsUpDownIcon, LayersIcon, PauseIcon, PlusIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { NO_MATCHES } from "#web/components/list-picker"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { useSidebar } from "#web/components/ui/sidebar"
import { ActivityMark } from "#web/sessions/activity-mark"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { EVERY_SPACE, pathText, treeOrder, useOpenOverview, useOpenSpace, useSwitchSpace } from "#web/spaces/switch"
import { activity } from "@/sessions/organization"
import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { divided, pausedBy, spaceOf, within } from "@/spaces/model"
import { sessionSpace } from "@/spaces/scope"
import { NEW_SPACE, PAUSED, PICKED_SPACE } from "@/spaces/text"
import { useApp } from "@/store"

export const SWITCH_SPACE = "Switch space"
const FIND_SPACE = "Find a space"
export const MANAGE_SPACES = "Manage spaces…"
/** How far each space stands in from the one around it, in rem. */
const INDENT = 1
const ROW = "flex min-h-8 w-full items-center gap-2 rounded-md px-2 py-1 text-left text-sm aria-selected:bg-accent pointer-coarse:min-h-11 [&_svg]:size-4 [&_svg]:shrink-0"

function SpaceActivity({ view, space }: { view: SpacesView; space: SpaceView }) {
  const held = within(view, space.id)
  return <ActivityMark activity={useApp(useShallow((state) => activity(state, Object.keys(state.statuses).filter((id) => held.has(sessionSpace(state, { id }) ?? "")))))} />
}

interface Choice {
  key: string
  label: string
  /** The spaces around it, which its place in the tree shows and only a screen reader says. */
  around?: string
  indent?: number
  space?: SpaceView
  picked?: boolean
  icon?: ReactNode
  testId: string
  pick: () => void
}

/** The spaces as a tree that what is typed filters, and below it what else to do with spaces. The arrow keys move over
 * all of them while the field keeps the focus. */
function Choices({ view, picked, pick, manage, create }: { view: SpacesView | null; picked: SpaceId | null; pick: (space: SpaceId | null) => void; manage: () => void; create: () => void }) {
  const [query, setQuery] = useState("")
  const prefix = useId()
  const list = useRef<HTMLDivElement>(null)
  const words = query.trim().toLowerCase()
  const matches = (text: string) => text.toLowerCase().includes(words)
  const tree = view === null ? [] : treeOrder(view).map((space) => ({ space, path: pathText(view, space) }))
  const spaces: Choice[] = [
    ...(matches(EVERY_SPACE) ? [{ key: ALL_SPACES, label: EVERY_SPACE, picked: picked === null, testId: "space-choice-all", pick: () => pick(null) }] : []),
    ...tree.filter(({ path }) => matches(path)).map(({ space, path }) => ({
      key: space.id,
      ...(words === "" ? { label: space.name, around: path.slice(0, -space.name.length), indent: space.depth - 1 } : { label: path }),
      space, picked: picked === space.id, testId: "space-choice", pick: () => pick(space.id),
    })),
  ]
  const actions: Choice[] = [
    { key: "manage", label: MANAGE_SPACES, icon: <LayersIcon />, testId: "manage-spaces", pick: manage },
    ...(view?.managed_by === null ? [{ key: "new", label: NEW_SPACE, icon: <PlusIcon />, testId: "switcher-new-space", pick: create }] : []),
  ]
  const choices = [...spaces, ...actions]
  const [selected, setSelected] = useState(() => Math.max(0, choices.findIndex((choice) => choice.picked)))
  const at = Math.min(selected, choices.length - 1)
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" })
  }, [at])
  const row = ({ key, label, around, indent = 0, space, picked, icon, testId, pick }: Choice, index: number) => (
    <button
      key={key}
      type="button"
      role="option"
      id={`${prefix}-${index}`}
      aria-selected={index === at}
      aria-current={picked || undefined}
      tabIndex={-1}
      className={ROW}
      style={{ paddingInlineStart: `${0.5 + indent * INDENT}rem` }}
      onPointerMove={() => setSelected(index)}
      onClick={pick}
      data-testid={testId}
      data-space={space?.id}
    >
      {icon}
      <span className={cn("min-w-0 truncate", picked && "font-medium")} title={label}><span className="sr-only">{around}</span>{label}</span>
      {space?.paused && <span className="flex shrink-0 items-center gap-1 text-xs text-muted-foreground"><PauseIcon aria-hidden className="size-3!" />{PAUSED}</span>}
      <span className="ml-auto flex shrink-0 items-center gap-2">
        {view && space && <SpaceActivity view={view} space={space} />}
        {picked && <CheckIcon aria-label="Picked" />}
      </span>
    </button>
  )
  return (
    <>
      <Input
        autoFocus
        role="combobox"
        aria-expanded
        aria-controls={`${prefix}-list`}
        aria-activedescendant={`${prefix}-${at}`}
        aria-autocomplete="list"
        aria-label={FIND_SPACE}
        placeholder={FIND_SPACE}
        value={query}
        autoCapitalize="none"
        autoCorrect="off"
        autoComplete="off"
        spellCheck={false}
        className="h-8 shrink-0"
        onChange={(event) => {
          setQuery(event.target.value)
          setSelected(0)
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault()
            setSelected(Math.max(0, Math.min(choices.length - 1, at + (event.key === "ArrowDown" ? 1 : -1))))
          } else if (event.key === "Enter") {
            event.preventDefault()
            choices[at]?.pick()
          }
        }}
        data-testid="space-search"
      />
      <div ref={list} id={`${prefix}-list`} role="listbox" aria-label={SWITCH_SPACE} className="-mx-1 min-h-0 flex-1 overflow-y-auto overscroll-contain px-1">
        {spaces.map(row)}
        {spaces.length === 0 && <p className="px-2 py-1.5 text-muted-foreground">{NO_MATCHES}</p>}
        <div aria-hidden className="my-1 border-t" />
        {actions.map((action, index) => row(action, spaces.length + index))}
      </div>
    </>
  )
}

/** Picks the space whose projects, sessions and pages show. It stands at the top of the sidebar, as a button of its rail,
 * or in the top row of a page on a phone. Nothing shows while there is only General. A picked space can always be left,
 * also while the spaces are read or that fails. */
export function SpaceSwitcher({ look }: { look: "sidebar" | "rail" | "page" }) {
  const view = useApp((state) => state.spaces)
  const picked = useApp((state) => state.space)
  const { setOpenMobile } = useSidebar()
  const switchTo = useSwitchSpace()
  const openOverview = useOpenOverview()
  const openSpace = useOpenSpace()
  const [open, setOpen] = useState(false)
  const [creating, setCreating] = useState(false)
  if (view === null ? picked === null : !divided(view)) return null
  const space = view && picked !== null ? spaceOf(view, picked) : undefined
  const label = picked === null ? EVERY_SPACE : view && space ? pathText(view, space) : PICKED_SPACE
  const paused = view !== null && picked !== null && pausedBy(view, picked) !== null
  const said = `${SWITCH_SPACE}. ${label}${paused ? `, ${PAUSED}` : ""}`
  const mark = paused ? <PauseIcon aria-hidden /> : <LayersIcon aria-hidden />
  const then = (run: () => void) => () => {
    setOpen(false)
    run()
  }
  return (
    <>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          {look === "rail" ? (
            <Button variant="ghost" size="icon-sm" aria-label={said} title={said} data-testid="space-switcher">{mark}</Button>
          ) : (
            <Button
              variant={look === "page" ? "ghost" : "outline"}
              className={cn("min-w-0 justify-start gap-2 px-2 font-semibold pointer-coarse:h-11", look === "page" ? "flex-1" : "w-full")}
              aria-label={said}
              title={label}
              data-testid={look === "page" ? "page-space-switcher" : "space-switcher"}
            >
              {mark}
              <span className="truncate">{label}</span>
              <ChevronsUpDownIcon aria-hidden className={cn("size-3.5 text-muted-foreground", look === "sidebar" && "ml-auto")} />
            </Button>
          )}
        </PopoverTrigger>
        <PopoverContent align="start" side={look === "rail" ? "right" : "bottom"} collisionPadding={8} aria-label={SWITCH_SPACE} className="w-72 max-w-[calc(100vw-1rem)] gap-1.5 p-2" onCloseAutoFocus={(event) => { if (creating) event.preventDefault() }}>
          <Choices
            view={view}
            picked={picked}
            pick={(id) => then(() => switchTo(id))()}
            manage={then(() => {
              setOpenMobile(false)
              openOverview()
            })}
            create={then(() => setCreating(true))}
          />
        </PopoverContent>
      </Popover>
      {view && creating && <NewSpaceDialog view={view} parent={ALL_SPACES} close={() => setCreating(false)} made={openSpace} />}
    </>
  )
}
