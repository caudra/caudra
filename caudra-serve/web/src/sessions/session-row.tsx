import {
  BotIcon,
  CircleAlertIcon,
  CircleIcon,
  ClipboardListIcon,
  CloudOffIcon,
  KeyRoundIcon,
  LoaderCircleIcon,
  MessageCircleQuestionIcon,
  MoreHorizontalIcon,
  PinIcon,
  ShieldAlertIcon,
  SquareTerminalIcon,
  type LucideIcon,
} from "lucide-react"
import { cn } from "cn"
import { DropdownMenu } from "radix-ui"
import {
  createContext,
  lazy,
  memo,
  Suspense,
  useContext,
  useEffect,
  useRef,
  useState,
  type ComponentProps,
  type MouseEvent,
  type RefObject,
} from "react"
import { toast } from "sonner"
import { useShallow } from "zustand/react/shallow"

import { endDrag, startSessionDrag } from "#web/center/dnd"
import { Button } from "#web/components/ui/button"
import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { useHeldCard, useHoverCard } from "#web/hooks/use-hover-cards"
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from "#web/components/ui/sidebar"
import type { ModelCatalog } from "@/composer/catalog"
import { useCoarsePointer, useTouchTargets } from "#web/hooks/use-mobile"
import { useClock } from "#web/hooks/use-now"
import { HOLD_FOR_MENU, useLongPress } from "#web/lib/long-press"
import { nodeOf } from "@/lib/node"
import { scrollerOf } from "#web/lib/scroller"
import { placeLabel } from "@/projects/api"
import { sessionLabel, type ListedSession } from "@/sessions/api"
import { PlanDots } from "#web/sessions/plan-line"
import { RailCard } from "#web/sessions/rail-card"
import RenameSession, { RENAME_KEY } from "#web/sessions/rename-form"
import {
  age,
  ATTENTION_LABELS,
  needsUser,
  pinOrder,
  planLine,
  sessionAttention,
  sessionMode,
  type Attention,
} from "@/sessions/organization"
import type { AgentMode } from "@/events/stream"
import { SelectionContext } from "#web/sessions/selection"
import {
  SessionHolder,
  shellsLabel,
  STOPPING,
  subagentsLabel,
  useShells,
  useSubagents,
} from "#web/status/session-status"
import { SpaceLine } from "#web/spaces/space-line"
import { useListedPlace } from "@/spaces/place"
import { usePageShown } from "#web/spaces/space-pages"
import { usePlaceText } from "#web/spaces/switch"
import { machineReachable, projectsOf, useApp, type AppState } from "@/store"

const SessionMenu = lazy(() => import("#web/sessions/session-actions"))
/** How long a pointer rests on a row before its card opens. */
export const ROW_CARD_DELAY_MS = 600
export const PIN_DRAG_TYPE = "application/x-caudra-session"
const MIDDLE_BUTTON = 1
const NO_PINS: ListedSession[] = []
const sortedPins = new WeakMap<ListedSession[], ListedSession[]>()
export const ARCHIVE = "Archive"
export const SESSION_ARCHIVED = "Session archived"
export const ARCHIVE_KEY = "e"
const SESSION_LIST = '[data-testid="sidebar-scroller"]'
export const SESSION_ROW = '[data-testid="session-row"]'
/** Keeps the row of the session `id` where it lists until the returned
 * release runs. Null where rows never move between sections. */
export const HoldInPlaceContext = createContext<((id: string) => () => void) | null>(null)

/** What a row calls `model`: its name in `catalog`, else its id without the provider. */
export function modelShortName(model: string, catalog: ModelCatalog | null): string {
  return catalog?.models.find((entry) => entry.id === model)?.name ?? model.slice(model.lastIndexOf("/") + 1)
}

export function actionFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not change the session")
}

/** The colour of a working session's spinner, by the mode its agent works in, as the TUI marks them. */
export const MODE_TONES: Record<AgentMode, string> = {
  build: "text-violet-600 dark:text-violet-400",
  plan: "text-pink-600 dark:text-pink-400",
}

export const TONES: Record<Attention, string> = {
  approval: "text-amber-600 dark:text-amber-400",
  secret: "text-teal-600 dark:text-teal-400",
  input: "text-sky-600 dark:text-sky-400",
  plan: "text-fuchsia-600 dark:text-fuchsia-400",
  provider: "text-orange-600 dark:text-orange-400",
  failed: "text-destructive",
  working: MODE_TONES.build,
  unseen: "text-emerald-700 dark:text-emerald-400",
}
/** Leaves room for the row's actions button, and hides the word it covers
 * once a pointer or the keyboard shows it. */
const UNDER_ACTIONS =
  "min-w-8 text-right group-hover/menu-item:invisible group-has-[:focus-visible]/menu-item:invisible group-has-[[aria-expanded=true]]/menu-item:invisible"
/** Leaves room for the rows at the top of the list and the heading of a section, which stay above the row. */
const BELOW_HEADING =
  "scroll-mt-[calc(var(--list-top,0px)+2rem)] max-md:scroll-mt-[calc(var(--list-top,0px)+2.75rem)] pointer-coarse:scroll-mt-[calc(var(--list-top,0px)+2.75rem)]"
/** Over the end of the row's title line, opaque so the title never shows through. */
const OVER_ROW =
  "absolute top-0 right-1 size-7 bg-sidebar-accent text-sidebar-accent-foreground opacity-0 hover:bg-[color-mix(in_oklch,var(--sidebar-accent),var(--sidebar-foreground)_8%)] aria-expanded:bg-[color-mix(in_oklch,var(--sidebar-accent),var(--sidebar-foreground)_8%)] dark:hover:bg-[color-mix(in_oklch,var(--sidebar-accent),var(--sidebar-foreground)_8%)] group-hover/menu-item:opacity-100 group-has-[:focus-visible]/menu-item:opacity-100 aria-expanded:opacity-100"

/** Opens `session` in a tab of its own on a middle click, where a click opens it in the focused one. */
export function middleClickOpens(open: (session: ListedSession, where: "tab") => void, session: ListedSession) {
  return {
    onMouseDown: (event: MouseEvent) => {
      if (event.button === MIDDLE_BUTTON) event.preventDefault()
    },
    onAuxClick: (event: MouseEvent) => {
      if (event.button !== MIDDLE_BUTTON) return
      event.preventDefault()
      open(session, "tab")
    },
  }
}

export function Glyph({ pill, pinned, mode = "build" }: { pill: Attention | null; pinned: boolean; mode?: AgentMode }) {
  const tone = pill ? TONES[pill] : undefined
  switch (pill) {
    case "approval":
      return <ShieldAlertIcon aria-hidden className={tone} />
    case "secret":
      return <KeyRoundIcon aria-hidden className={tone} />
    case "input":
      return <MessageCircleQuestionIcon aria-hidden className={tone} />
    case "plan":
      return <ClipboardListIcon aria-hidden className={tone} />
    case "provider":
      return <CloudOffIcon aria-hidden className={tone} />
    case "failed":
      return <CircleAlertIcon aria-hidden className={tone} />
    case "working":
      return <LoaderCircleIcon aria-hidden className={cn(MODE_TONES[mode], "animate-spin motion-reduce:animate-none")} data-testid="status-spinner" data-mode={mode} />
    case "unseen":
      return <CircleIcon aria-hidden className={cn(tone, "scale-50 fill-current")} />
    case null:
      return pinned ? (
        <PinIcon aria-label="Pinned" className="scale-75 text-muted-foreground" />
      ) : (
        <span aria-hidden className="size-4 shrink-0" />
      )
  }
}

/** The button that opens a row's actions: over the row's end until a
 * pointer or the keyboard reaches the row, beside it on a touch screen. */
export function ActionsTrigger({ title, ...props }: ComponentProps<typeof Button> & { title: string }) {
  const touch = useTouchTargets()
  return (
    <Button
      variant="ghost"
      size="icon"
      aria-label={`Actions for ${title}`}
      {...props}
      className={touch ? "size-11 shrink-0" : OVER_ROW}
    >
      <MoreHorizontalIcon />
    </Button>
  )
}

/** Archives `session`, or null where it is archived or its machine is out of reach. */
function useArchive(session: ListedSession): (() => void) | null {
  const change = useApp((state) => state.changeSession)
  const reachable = useApp((state) => machineReachable(state, nodeOf(session), session.id))
  return reachable && session.archivedAt == null
    ? () => void change(session, { archived: true }, SESSION_ARCHIVED).catch(actionFailed)
    : null
}

/** The rows of the sidebar around `element` that nothing hides, from the top
 * down. None around a row that stands elsewhere, as beside the tasks. */
export function visibleRows(element: Element): HTMLElement[] {
  const rows = element.closest(SESSION_LIST)?.querySelectorAll<HTMLElement>(SESSION_ROW) ?? []
  return [...rows].filter((row) => row.closest("details:not([open]), [hidden]") === null)
}

/** Where the keyboard goes once the rows `leaving` leave the sidebar around
 * `element`: the first row shown after them that stays, else the last one
 * before them. */
export function rowAfter(element: Element, leaving: ReadonlySet<string>): HTMLElement | null {
  const rows = visibleRows(element)
  const stays = (row: HTMLElement) => !leaving.has(row.dataset.sessionId!)
  const last = rows.findLastIndex((row) => !stays(row))
  return rows.slice(last + 1).find(stays) ?? rows.slice(0, last).findLast(stays) ?? null
}

/** `count` as an icon and a number, in words for a tooltip and a screen
 * reader, and nothing at 0. */
function RowCount({
  icon: Icon,
  count,
  words,
  testId,
}: {
  icon: LucideIcon
  count: number
  words: (count: number) => string
  testId: string
}) {
  if (count === 0) return null
  return (
    <span className="flex shrink-0 items-center gap-0.5 tabular-nums" data-testid={testId}>
      <Icon aria-hidden />
      <span aria-hidden>{count}</span>
      <span className="sr-only">{words(count)}</span>
    </span>
  )
}

/** Scrolls the list holding `row` as little as it takes to show it, once it shows the open session.
 * Its scroll margin is the room for what stays at the top of the list and would cover it. Only that
 * list scrolls: `scrollIntoView` would also scroll a sliding sheet or the page. A hidden row leaves
 * the list to what shows in its place. */
export function revealRow(row: Element) {
  const list = scrollerOf(row)
  const box = row.getBoundingClientRect()
  if (!list || box.height === 0) return
  const shown = list.getBoundingClientRect()
  const top = shown.top + (parseFloat(getComputedStyle(row).scrollMarginTop) || 0)
  if (box.top < top) list.scrollTop -= top - box.top
  else if (box.bottom > shown.bottom) list.scrollTop += box.bottom - shown.bottom
}

export function useRevealedWhileActive(element: RefObject<HTMLElement | null>, active: boolean) {
  useEffect(() => {
    if (active && element.current) revealRow(element.current)
  }, [active, element])
}

/** The pinned rows of `listed` in their order, sorted once per list. */
function pinsOf(listed: ListedSession[] | null): ListedSession[] {
  if (listed === null) return NO_PINS
  let pins = sortedPins.get(listed)
  if (pins === undefined) {
    pins = listed.filter((row) => row.pinned).sort(pinOrder)
    sortedPins.set(listed, pins)
  }
  return pins
}

/** Where `session` sits among the pins, and the pins a move up or down puts it before, as
 * values that change only when the move does, so a new list leaves the row alone. */
function pinPlace(state: AppState, session: ListedSession) {
  const pins = session.pinned ? pinsOf(state.listed) : NO_PINS
  const index = pins.findIndex((row) => row.id === session.id)
  return {
    first: index <= 0,
    last: index === pins.length - 1,
    up: index > 0 ? pins[index - 1]!.id : undefined,
    down: index >= 0 && index < pins.length - 1 ? (pins[index + 2]?.id ?? null) : undefined,
  }
}

/** Moves pinned `session` a place up or down among the pins, and whether it is the first or the last. */
export function usePinMove(session: ListedSession) {
  const reorder = useApp((state) => state.reorderPin)
  const { first, last, up, down } = useApp(useShallow((state) => pinPlace(state, session)))
  const move = (direction: -1 | 1) => {
    const before = direction < 0 ? up : down
    if (before === undefined) return
    void reorder(session.id, before).catch(actionFailed)
  }
  return { move, first, last }
}

/** What the sidebar calls `session`, as {@link sessionLabel} names it. */
export function useSessionLabel(session: ListedSession): string {
  const openTitle = useApp((state) => state.sessions[session.id]?.title)
  return sessionLabel(session, openTitle)
}

/** Where `session` works, unless that is just what the picked row is called. */
function RowPlace({ session }: { session: ListedSession }) {
  const { space, place } = useListedPlace(session)
  const picked = useApp((state) => state.group)
  const projects = useApp((state) => projectsOf(state, nodeOf(session)))
  const scope = picked !== null && nodeOf(picked) === nodeOf(session) ? placeLabel(picked.root, projects ?? []) : null
  return (space !== null || place !== scope) && <SpaceLine space={space} rest={place} data-testid="session-place" />
}

/** `compact` takes one line, and one more for a plan, and ends with the space of the session, for the
 * lists over every space. A click runs `visit` where the session waits for something in particular. */
export const SessionRow = memo(function SessionRow({ session, compact = false, visit }: { session: ListedSession; compact?: boolean; visit?: () => void }) {
  const home = usePlaceText(session)
  const updated = useClock((now) => session.updatedAt && age(session.updatedAt, now))
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const covered = usePageShown()
  const held = useApp((state) => !state.statusLive && Object.hasOwn(state.held, session.id))
  const pill = useApp((state) => sessionAttention(state, session.id))
  const stopping = useApp(
    (state) => Object.hasOwn(state.statuses, session.id) && state.statuses[session.id]!.stopping === true
  )
  const subagents = useSubagents(session.id)
  const shells = useShells(session.id)
  const { isMobile, setOpenMobile } = useSidebar()
  const touch = useTouchTargets()
  const [activated, setActivated] = useState(false)
  const [menu, setMenu] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const button = useRef<HTMLButtonElement>(null)
  const renamed = useRef(false)
  useRevealedWhileActive(button, active)
  useEffect(() => {
    if (renamed.current && !renaming) button.current?.focus()
    renamed.current = renaming
  }, [renaming])
  const selection = useContext(SelectionContext)
  const holdInPlace = useContext(HoldInPlaceContext)
  const acting = menu || renaming
  useEffect(() => (acting && holdInPlace !== null ? holdInPlace(session.id) : undefined), [acting, holdInPlace, session.id])
  const archive = useArchive(session)
  const [card, setCard] = useHoverCard(session.id)
  const { hold, openChange, dismiss: dismissCard } = useHeldCard(button, card, setCard)
  const showMenu = (shown: boolean) => {
    if (shown) {
      dismissCard()
      setActivated(true)
    }
    setMenu(shown)
  }
  const press = useLongPress(() => showMenu(true))
  const coarse = useCoarsePointer()
  const reorder = useApp((state) => state.reorderPin)
  const blocked = useApp((state) => state.sessionActionBusy || !machineReachable(state, nodeOf(session), session.id))
  const { move } = usePinMove(session)
  const title = useSessionLabel(session)
  const attentive = stopping || needsUser(pill)
  const mode = useApp((state) => sessionMode(state, session.id))
  const plan = useApp((state) => (attentive || pill === "working" ? planLine(state, session.id) : null))
  const word = stopping ? STOPPING : attentive ? ATTENTION_LABELS[pill!] : pill === "working" ? null : updated
  const content = (
    <SidebarMenuButton
      ref={button}
      size={compact ? "sm" : "lg"}
      isActive={active && !covered}
      draggable={!touch && !renaming}
      onDragStart={(event) => {
        dismissCard()
        startSessionDrag(event.dataTransfer, session)
      }}
      onDragEnd={endDrag}
      {...middleClickOpens(open, session)}
      onClick={(event) => {
        dismissCard()
        if (selection !== null && (event.shiftKey || event.metaKey || event.ctrlKey)) {
          selection.pick(session.id, event.shiftKey)
          return
        }
        selection?.clear()
        if (visit) visit()
        else open(session)
        if (isMobile) setOpenMobile(false)
      }}
      onKeyDown={(event) => {
        if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
        if (event.key === RENAME_KEY) {
          event.preventDefault()
          dismissCard()
          setRenaming(true)
        } else if (event.key === ARCHIVE_KEY && archive !== null) {
          event.preventDefault()
          rowAfter(event.currentTarget, new Set([session.id]))?.focus()
          archive()
        }
      }}
      data-testid="session-row"
      data-session-id={session.id}
      data-held={held}
      data-attention={pill ?? undefined}
      data-selected={selection?.selected.has(session.id) || undefined}
      className={cn("relative min-w-0 flex-1 data-selected:bg-sidebar-accent data-selected:ring-1 data-selected:ring-sidebar-ring", compact ? "h-auto min-h-7 py-1 text-sm pointer-coarse:min-h-11" : `h-auto py-1.5 ${BELOW_HEADING}`)}
    >
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex min-w-0 items-center gap-2">
          <Glyph pill={pill} pinned={session.pinned === true} mode={mode} />
          <span className={cn("min-w-0 flex-1 truncate", (needsUser(pill) || pill === "unseen") && "font-medium")}>
            {title}
          </span>
          {compact && (
            <span className={cn("max-w-2/5 shrink-0 truncate text-xs font-normal text-muted-foreground", !touch && UNDER_ACTIONS)} data-testid="session-space">
              {home}
              {word && <span className="sr-only">{home && ", "}{word}</span>}
            </span>
          )}
          {word && !compact && (
            <span
              className={cn(
                "shrink-0 text-xs font-normal tabular-nums",
                attentive && pill ? TONES[pill] : "text-muted-foreground",
                !touch && UNDER_ACTIONS
              )}
              data-testid={attentive ? "attention-pill" : "session-age"}
            >
              {word}
            </span>
          )}
        </span>
        {!compact && <span className="flex min-w-0 items-center gap-2 pl-6 text-xs font-normal text-muted-foreground empty:hidden [&_svg]:size-3!">
          <RowPlace session={session} />
          <SessionHolder id={session.id} node={nodeOf(session)} quiet />
          <RowCount icon={BotIcon} count={subagents} words={subagentsLabel} testId="subagent-count" />
          <RowCount icon={SquareTerminalIcon} count={shells ?? 0} words={shellsLabel} testId="shell-count" />
        </span>}
        {plan && (
          <span className="flex min-w-0 pl-6 text-xs font-normal text-muted-foreground">
            <PlanDots line={plan} hover={!touch} onEnter={dismissCard} />
          </span>
        )}
      </span>
    </SidebarMenuButton>
  )
  const row = touch ? (
    content
  ) : (
    <HoverCard open={card} onOpenChange={openChange} openDelay={ROW_CARD_DELAY_MS} closeDelay={0}>
      <HoverCardTrigger asChild {...hold}>
        {content}
      </HoverCardTrigger>
      <HoverCardContent side="right" align="start" sideOffset={0} className="w-72 data-closed:animate-none">
        <RailCard session={session} pill={pill} onReveal={dismissCard} />
      </HoverCardContent>
    </HoverCard>
  )
  return (
    <DropdownMenu.Root open={menu} onOpenChange={showMenu}>
      <SidebarMenuItem
        {...press}
        className={HOLD_FOR_MENU}
        onContextMenu={(event) => {
          event.preventDefault()
          showMenu(true)
        }}
        draggable={session.pinned && !renaming && !blocked && !coarse}
        onDragStart={(event) => {
          event.dataTransfer.setData(PIN_DRAG_TYPE, session.id)
          event.dataTransfer.effectAllowed = "move"
        }}
        onDragOver={(event) => {
          if (session.pinned && event.dataTransfer.types.includes(PIN_DRAG_TYPE)) event.preventDefault()
        }}
        onDrop={(event) => {
          const id = event.dataTransfer.getData(PIN_DRAG_TYPE)
          if (id && session.pinned) {
            event.preventDefault()
            event.stopPropagation()
            void reorder(id, session.id).catch(actionFailed)
          }
        }}
        onKeyDown={(event) => {
          if (session.pinned && event.altKey && event.shiftKey && ["ArrowUp", "ArrowDown"].includes(event.key)) {
            event.preventDefault()
            move(event.key === "ArrowUp" ? -1 : 1)
          }
        }}
      >
        {renaming ? (
          <RenameSession session={session} close={() => setRenaming(false)} />
        ) : (
          <div className="flex min-w-0 items-center">
            {row}
            <DropdownMenu.Trigger asChild>
              <ActionsTrigger title={title} />
            </DropdownMenu.Trigger>
          </div>
        )}
        {activated && (
          <Suspense fallback={null}>
            <SessionMenu session={session} renaming={renaming} setRenaming={setRenaming} />
          </Suspense>
        )}
      </SidebarMenuItem>
    </DropdownMenu.Root>
  )
})
