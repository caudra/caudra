import {
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronDownIcon,
  GripVerticalIcon,
  ListOrderedIcon,
  ListStartIcon,
  MoreHorizontalIcon,
  NavigationIcon,
  PencilIcon,
  ReplaceIcon,
  SendIcon,
  Trash2Icon,
  XIcon,
  type LucideIcon,
} from "lucide-react"
import {
  useContext,
  useEffect,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type ElementType,
  type FocusEvent,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
  type RefObject,
} from "react"
import { createPortal } from "react-dom"
import { toast } from "sonner"

import {
  QUEUE_REFUSAL_TEXTS,
  type OwnerQueue,
  type OwnerQueueChange,
  type OwnerQueueItem,
} from "@/acp/controls"
import {
  ACTION_LABELS,
  actionLabel,
  COLLAPSE_LABEL,
  DELIVERY_TIPS,
  DISMISS_LABEL,
  SECTION_NAMES,
  barredByCompact,
  dropTarget,
  laneMove,
  moveOf,
  MOVES_WAIT_TEXT,
  offersTogether,
  openLane,
  otherDelivery,
  positionText,
  queueActions,
  queuedText,
  runOf,
  ROW_MENU_LABEL,
  sectionHeading,
  stepPlace,
  TOGETHER_LABEL,
  TRAY_LABEL,
  traySections,
  rowMeta,
  waitingCount,
  type DropTarget,
  queueAbilities,
  type QueueAction,
  type QueueMode,
  type QueueMove,
} from "@/composer/lanes"
import { AREA_ATTRIBUTE, ROW_ATTRIBUTE, SECTION_ATTRIBUTE, useQueueDrag } from "#web/composer/sortable"
import { focusDropped, useAnnouncer } from "#web/composer/use-announcer"
import { Sticky, StickyScope } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { MenuActions } from "#web/components/ui/menu-parts"
import { selectedMode } from "@/controls/model"
import { Sheet, SheetContent, SheetTitle } from "#web/components/ui/sheet"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { isTextField } from "#web/lib/soft-keyboard"
import { chatOpenFor, controlsOf, movesFull, noticeOf, sessionFeatures, shownQueue, StoreContext, useApp } from "@/store"

const CHANGE_FAILED = "Could not update the queue."
const KEYBOARD_HELP =
  "Up and Down move between prompts. Alt+Up and Alt+Down reorder. Period opens the actions. Escape returns to the message box."
const ACTION_KEYS: Partial<Record<QueueAction, string>> = { send: "S", edit: "E", guide: "G", next: "N", replace: "R", delete: "D" }
export const QUEUE_ACTION_ICONS: Record<QueueAction, LucideIcon> = {
  send: SendIcon,
  edit: PencilIcon,
  up: ArrowUpIcon,
  down: ArrowDownIcon,
  guide: NavigationIcon,
  next: ListStartIcon,
  replace: ReplaceIcon,
  delete: Trash2Icon,
}
const KEY_ACTIONS: Record<string, QueueAction> = { s: "send", e: "edit", g: "guide", n: "next", r: "replace", d: "delete", Delete: "delete" }
const MENU_KEYS = new Set([".", "Enter"])
const TOGETHER_KEY = "b"
const STEPS: Record<string, -1 | 1> = { ArrowUp: -1, ArrowDown: 1 }
const ROW_FOCUS = `[${ROW_ATTRIBUTE}][tabindex="0"]`

export interface TrayHandle {
  /** Moves focus into the tray, opening it on a phone. False when nothing waits. */
  focus: () => boolean
}

/** The row that last held focus, so focus can follow its entry when the row goes. */
interface HeldFocus {
  id: number
  messageId: string | null
  index: number
  element: HTMLElement
}

function rowLabel(item: OwnerQueueItem, mode: QueueMode): string {
  return item.lane === "compact" ? item.summary : `${item.summary}. ${rowMeta(item, mode).join(", ")}`
}

function Notice({ text, dismiss }: { text: string; dismiss: () => void }) {
  return (
    <div className="flex items-center gap-1 px-1 text-xs text-muted-foreground" data-testid="queue-notice">
      <p className="min-w-0 flex-1">{text}</p>
      <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" aria-label={DISMISS_LABEL} data-keeps-keyboard onClick={dismiss}>
        <XIcon />
      </Button>
    </div>
  )
}

/** The session's queue: its count, in `summaryIn` where given, which opens the
 * tray above the message box, or on a phone the same tray in a sheet. The
 * tray holds sections in the order turns claim them, rows to drag, a menu per
 * row, and keys while it has focus. A notice shows while the tray is shut. */
export function QueueTray({
  sessionId,
  returnFocus,
  summaryIn,
  ref,
}: {
  sessionId: string
  returnFocus: () => void
  summaryIn?: HTMLElement | null
  ref?: Ref<TrayHandle>
}) {
  const queue = useApp((state) => shownQueue(controlsOf(state, sessionId)))
  const notice = useApp((state) => controlsOf(state, sessionId).queueNotice)
  const patchControls = useApp((state) => state.patchControls)
  const phone = useSmallScreen()
  const [open, setOpen] = useState(false)
  const [collapsed, setCollapsed] = useState(true)
  const [focusWanted, setFocusWanted] = useState(false)
  const [spoken, announce] = useAnnouncer()
  const held = useRef<HeldFocus | null>(null)
  const summaryWanted = useRef(false)
  const summaryButton = useRef<HTMLButtonElement>(null)
  const trayId = useId()
  const waiting = queue === null ? 0 : waitingCount(queue.items)
  useImperativeHandle(ref, () => ({
    focus: () => {
      if (waiting === 0) return false
      if (phone) setOpen(true)
      setCollapsed(false)
      setFocusWanted(true)
      return true
    },
  }), [waiting, phone])

  useEffect(() => {
    if (notice !== null) announce(notice.text)
  }, [notice])

  useLayoutEffect(() => {
    const lost = held.current !== null && !held.current.element.isConnected && focusDropped()
    const wanted = summaryWanted.current
    if (!wanted && !lost) return
    summaryWanted.current = false
    held.current = null
    if (wanted && summaryButton.current) summaryButton.current.focus()
    else if (lost) returnFocus()
  })

  const dismiss = () => patchControls(sessionId, { queueNotice: null })
  // A modal sheet hides everything outside it from assistive technology, so while it is open the one live region moves into it.
  const sheetOpen = phone && open && waiting > 0
  const expanded = waiting > 0 && (phone ? open : !collapsed)
  const live = (
    <p className="sr-only" role="status" aria-atomic data-testid="queue-announcement">
      {spoken}
    </p>
  )
  const body = (shown: OwnerQueue, Title: ElementType, leave: () => void, collapse?: () => void) => (
    <TrayBody
      sessionId={sessionId}
      queue={shown}
      notice={notice === null ? null : <Notice text={notice.text} dismiss={dismiss} />}
      Title={Title}
      held={held}
      focusWanted={focusWanted}
      focusTaken={() => setFocusWanted(false)}
      announce={announce}
      collapse={collapse}
      leave={leave}
    />
  )
  const summary = waiting > 0 && (
    <button
      ref={summaryButton}
      type="button"
      className="queue-summary"
      aria-expanded={expanded}
      aria-controls={expanded && !phone ? trayId : undefined}
      title={TRAY_LABEL}
      data-keeps-keyboard
      onClick={() => (phone ? setOpen(true) : setCollapsed(!collapsed))}
      data-testid="queue-summary"
    >
      <ListOrderedIcon aria-hidden />
      <span>{queuedText(waiting)}</span>
    </button>
  )
  const placed = summaryIn === undefined ? summary : summaryIn !== null && summary && createPortal(summary, summaryIn)
  const noticeRow = notice !== null && (
    <div className="queue-dock">
      <Notice text={notice.text} dismiss={dismiss} />
    </div>
  )
  const dock =
    queue === null || waiting === 0 ? (
      noticeRow
    ) : phone ? (
      <>
        {!sheetOpen && noticeRow}
        <Sheet open={open} onOpenChange={setOpen}>
          <SheetContent
            side="bottom"
            className="queue-sheet"
            aria-describedby={undefined}
            onOpenAutoFocus={(event) => {
              event.preventDefault()
              ;(event.currentTarget as HTMLElement).querySelector<HTMLElement>(ROW_FOCUS)?.focus()
            }}
            onCloseAutoFocus={(event) => {
              // Focus going back to the message box would raise the keyboard the sheet put away.
              event.preventDefault()
              if (focusDropped()) summaryButton.current?.focus()
            }}
          >
            {sheetOpen && live}
            {body(queue, SheetTitle, () => {
              setOpen(false)
              returnFocus()
            })}
          </SheetContent>
        </Sheet>
      </>
    ) : collapsed ? (
      noticeRow
    ) : (
      <section id={trayId} className="queue-dock" aria-label={TRAY_LABEL} data-testid="queue-tray">
        {body(queue, "h2", returnFocus, () => {
          summaryWanted.current = !isTextField(document.activeElement)
          setCollapsed(true)
        })}
      </section>
    )
  return (
    <>
      {!sheetOpen && live}
      {dock}
      {placed}
    </>
  )
}

function TrayBody({
  sessionId,
  queue,
  notice,
  Title,
  held,
  focusWanted,
  focusTaken,
  announce,
  collapse,
  leave,
}: {
  sessionId: string
  queue: OwnerQueue
  notice: ReactNode
  Title: ElementType
  held: RefObject<HeldFocus | null>
  focusWanted: boolean
  focusTaken: () => void
  announce: (text: string) => void
  collapse?: () => void
  leave: () => void
}) {
  const store = useContext(StoreContext)!
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const selected = useApp((state) => selectedMode(state.sessions[sessionId]?.configOptions ?? []))
  const inForce = useApp((state) => state.sessions[sessionId]?.inForce ?? null)
  const mode: QueueMode = { selected, inForce }
  const editing = useApp((state) => controlsOf(state, sessionId).queueEdit?.id ?? null)
  const changeOwnerQueue = useApp((state) => state.changeOwnerQueue)
  const moveQueued = useApp((state) => state.moveQueued)
  const editQueued = useApp((state) => state.editQueued)
  const abilities = queueAbilities(features)
  const helpId = useId()
  const list = useRef<HTMLDivElement>(null)
  const [focused, setFocused] = useState<number | null>(null)
  const [expanded, setExpanded] = useState<ReadonlySet<number>>(() => new Set())
  const [menu, setMenu] = useState<number | null>(null)
  const drag = useQueueDrag({
    list,
    items: queue.items,
    resolve: (id, section, slot) => dropTarget(queue.items, id, section, slot, abilities),
    drop: (id, target: DropTarget) => {
      const queueMove = moveOf(queue.items, id, target)
      if (queueMove) void move(queueMove)
    },
  })
  const dragging = drag.dragging
  const sections = traySections(queue.items, dragging && openLane(queue.items, dragging.id))
  const rows = sections.flatMap((section) => section.items)
  const roving = rows.find((item) => item.id === focused) ?? rows[0]
  const listed = () => controlsOf(store.getState(), sessionId).queue

  const rowElement = (id: number) => list.current?.querySelector<HTMLElement>(`[${ROW_ATTRIBUTE}="${id}"]`)

  useLayoutEffect(() => {
    if (!focusWanted) return
    list.current?.querySelector<HTMLElement>(ROW_FOCUS)?.focus()
    focusTaken()
  }, [focusWanted])

  useLayoutEffect(() => {
    const was = held.current
    if (!was || was.element.isConnected || !focusDropped()) return
    const next =
      rows.find((item) => item.id === was.id) ??
      (was.messageId === null ? undefined : rows.find((item) => item.messageId === was.messageId)) ??
      rows[Math.min(was.index, rows.length - 1)]
    if (next) rowElement(next.id)?.focus()
  }, [queue])

  function holdFocus(event: FocusEvent<HTMLElement>, item: OwnerQueueItem) {
    if (event.target !== event.currentTarget) return
    setFocused(item.id)
    held.current = { id: item.id, messageId: item.messageId, index: rows.indexOf(item), element: event.currentTarget }
  }

  function releaseFocus(event: FocusEvent<HTMLElement>) {
    const element = event.currentTarget
    if (event.target !== element) return
    queueMicrotask(() => {
      if (held.current?.element === element && element.isConnected) held.current = null
    })
  }

  /** Runs a queue change, and once it applied says where entry `id` now waits. */
  async function guarded(work: () => Promise<boolean>, id?: number) {
    try {
      const applied = await work()
      const after = listed()
      const position = applied && id !== undefined && after ? positionText(after.items, id) : null
      if (position) announce(position)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : CHANGE_FAILED)
    }
  }

  const change = (change: OwnerQueueChange, id?: number) => guarded(() => changeOwnerQueue(sessionId, change), id)

  function move(queueMove: QueueMove) {
    if (movesFull(controlsOf(store.getState(), sessionId))) return store.getState().patchControls(sessionId, { queueNotice: noticeOf(MOVES_WAIT_TEXT) })
    return guarded(() => moveQueued(sessionId, queueMove), queueMove.id)
  }

  function step(item: OwnerQueueItem, up: boolean) {
    if (stepPlace(queue.items, item.id, up) !== undefined) return move({ kind: "step", id: item.id, up })
  }

  async function run(action: QueueAction, item: OwnerQueueItem) {
    switch (action) {
      case "send":
        return change({ kind: "send", id: item.id }, item.id)
      case "edit":
        try {
          await editQueued(sessionId, item.id)
          leave()
        } catch (error) {
          toast.error(error instanceof Error ? error.message : CHANGE_FAILED)
        }
        return
      case "up":
      case "down":
        return step(item, action === "up")
      case "guide":
      case "next":
        return move(laneMove(item, action))
      case "replace":
        return change({ kind: "admission", id: item.id, admission: "interrupt" }, item.id)
      case "delete":
        return change({ kind: "remove", id: item.id }, item.id)
    }
  }

  function onRowKeyDown(event: KeyboardEvent<HTMLLIElement>, item: OwnerQueueItem, actions: QueueAction[]) {
    if (event.target !== event.currentTarget || event.ctrlKey || event.metaKey) return
    const direction = STEPS[event.key]
    const reorder = event.altKey || event.shiftKey
    if (reorder && !direction) return
    const at = rows.indexOf(item)
    let handled = true
    if (direction && reorder) {
      const action = direction < 0 ? "up" : "down"
      if (ready && actions.includes(action)) void step(item, direction < 0)
    } else if (direction) rowElement(rows[at + direction]?.id ?? item.id)?.focus()
    else if (event.key === "Home") rowElement(rows[0].id)?.focus()
    else if (event.key === "End") rowElement(rows[rows.length - 1].id)?.focus()
    else if (event.key === "Escape") leave()
    else if (MENU_KEYS.has(event.key)) setMenu(item.id)
    else if (event.key === TOGETHER_KEY && offersTogether(queue.items) && ready)
      void change({ kind: "delivery", delivery: otherDelivery(queue.delivery) })
    else {
      const action = KEY_ACTIONS[event.key]
      handled = action !== undefined && actions.includes(action) && ready
      if (handled) void run(action, item)
    }
    if (handled) event.preventDefault()
  }

  const target = dragging?.target ?? null
  const badge =
    target?.kind === "lane"
      ? ACTION_LABELS[target.admission === "steer" ? "guide" : "next"]
      : dragging?.hovered && barredByCompact(queue.items, dragging.id, dragging.hovered.section, dragging.hovered.slot)
        ? QUEUE_REFUSAL_TEXTS.crossesCompact
        : null

  return (
    <div className="queue-tray" onClickCapture={drag.onClickCapture} onPointerDownCapture={drag.onPointerDownCapture}>
      <div className="queue-header">
        <Title className="text-sm font-medium">
          Queue <span className="text-muted-foreground">· {waitingCount(queue.items)}</span>
        </Title>
        {offersTogether(queue.items) && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="ml-auto aria-pressed:bg-accent aria-pressed:text-accent-foreground pointer-coarse:min-h-11"
            disabled={!ready}
            aria-pressed={queue.delivery === "batch"}
            title={DELIVERY_TIPS[queue.delivery]}
            data-keeps-keyboard
            onClick={() => void change({ kind: "delivery", delivery: otherDelivery(queue.delivery) })}
          >
            {TOGETHER_LABEL}
          </Button>
        )}
        {collapse && (
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            className={`pointer-coarse:size-11 ${offersTogether(queue.items) ? "" : "ml-auto"}`}
            aria-label={COLLAPSE_LABEL}
            aria-expanded
            data-keeps-keyboard
            onClick={collapse}
          >
            <ChevronDownIcon />
          </Button>
        )}
      </div>
      <p id={helpId} className="sr-only">
        {KEYBOARD_HELP}
      </p>
      {notice}
      <div
        ref={list}
        className="queue-list"
        data-sorting={dragging ? "" : undefined}
        data-refused={dragging && dragging.target === null ? "" : undefined}
      >
        {dragging?.slot && (
          <div
            className="queue-drop-slot"
            style={{ top: dragging.slot.top, height: dragging.slot.bottom - dragging.slot.top }}
            data-testid="queue-drop-slot"
          />
        )}
        {sections.map(({ section, items }) => {
          const lit = target?.kind === "lane" && target.section === section
          return (
            <div
              key={section}
              {...{ [SECTION_ATTRIBUTE]: section }}
              className="queue-section"
              data-drop-target={lit ? "" : undefined}
              role="group"
              aria-label={SECTION_NAMES[section]}
            >
              <StickyScope>
                <Sticky className="queue-section-name">
                  <h3>{sectionHeading(section, items.filter((item) => item.lane !== "compact").length)}</h3>
                </Sticky>
              </StickyScope>
              <ol className="flex flex-col gap-1">
                {items.map((item) => {
                  const actions = ready && editing !== item.id ? queueActions(queue.items, item, abilities, mode) : []
                  const draggable = ready && runOf(queue.items, item.id).length > 0
                  const dragged = dragging?.id === item.id
                  const badged = dragged ? badge : null
                  return (
                    <li
                      key={item.id}
                      {...{ [ROW_ATTRIBUTE]: item.id }}
                      className="queue-row"
                      data-testid="owner-queued-prompt"
                      data-lane={item.lane}
                      tabIndex={item === roving ? 0 : -1}
                      aria-label={rowLabel(item, mode)}
                      aria-describedby={helpId}
                      aria-current={editing === item.id ? "true" : undefined}
                      onFocus={(event) => holdFocus(event, item)}
                      onBlur={releaseFocus}
                      onKeyDown={(event) => onRowKeyDown(event, item, actions)}
                    >
                      <span
                        className="queue-grip"
                        aria-hidden
                        data-draggable={draggable ? "" : undefined}
                        {...(draggable ? drag.grip(item.id) : {})}
                      >
                        {draggable && <GripVerticalIcon className="size-4" />}
                      </span>
                      <div
                        className="queue-row-body"
                        data-keeps-keyboard
                        onClick={() =>
                          setExpanded((shown) => {
                            const next = new Set(shown)
                            if (!next.delete(item.id)) next.add(item.id)
                            return next
                          })
                        }
                      >
                        <p className={expanded.has(item.id) ? "whitespace-pre-wrap" : "line-clamp-2"} data-testid="queue-row-text">
                          {item.summary}
                        </p>
                        <p className="queue-row-meta">{rowMeta(item, mode).join(" · ")}</p>
                      </div>
                      {badged && (
                        <span className="queue-drag-badge" data-refused={target === null ? "" : undefined} data-testid="queue-drag-badge">
                          {badged}
                        </span>
                      )}
                      <DropdownMenu open={menu === item.id} onOpenChange={(open) => setMenu(open ? item.id : null)}>
                        <DropdownMenuTrigger asChild>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            className={`shrink-0 pointer-coarse:size-11 ${badged ? "hidden" : dragged ? "invisible" : ""}`}
                            tabIndex={-1}
                            disabled={actions.length === 0}
                            aria-label={ROW_MENU_LABEL}
                          >
                            <MoreHorizontalIcon />
                          </Button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent
                          align="end"
                          onCloseAutoFocus={(event) => {
                            event.preventDefault()
                            rowElement(item.id)?.focus()
                          }}
                        >
                          <MenuActions kind="dropdown" actions={actions.map((action) => ({
                            label: actionLabel(action, item, mode),
                            icon: QUEUE_ACTION_ICONS[action],
                            shortcut: ACTION_KEYS[action],
                            destructive: action === "delete",
                            onSelect: () => void run(action, item),
                          }))} />
                        </DropdownMenuContent>
                      </DropdownMenu>
                    </li>
                  )
                })}
              </ol>
              {items.length === 0 && <div {...{ [AREA_ATTRIBUTE]: "" }} className="queue-drop-area" />}
            </div>
          )
        })}
      </div>
    </div>
  )
}
