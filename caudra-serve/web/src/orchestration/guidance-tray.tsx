import { GripVerticalIcon, MoreHorizontalIcon, XIcon } from "lucide-react"
import { useContext, useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { toast } from "sonner"

import type { OwnerQueue, TaskQueueChange } from "@/acp/controls"
import "#web/composer/composer.css"
import {
  DISMISS_LABEL,
  EDIT_CANCEL,
  EDIT_SAVE,
  EDITING_TEXT,
  MOVES_WAIT_TEXT,
  SECTION_NAMES,
  TOGETHER_LABEL,
  dropTarget,
  moveOf,
  otherDelivery,
  positionText,
  runOf,
  sectionHeading,
  stepPlace,
  traySections,
  type QueueMove,
  type TrayItem,
} from "@/composer/lanes"
import { AREA_ATTRIBUTE, ROW_ATTRIBUTE, SECTION_ATTRIBUTE, useQueueDrag } from "#web/composer/sortable"
import {
  FROM_AGENT_TEXT,
  GUIDANCE_ROW_MENU_LABEL,
  GUIDANCE_TRAY_LABEL,
  TASK_ACTION_LABELS,
  TASK_DELIVERY_TIPS,
  guidanceIdOf,
  offersTaskTogether,
  taskActions,
  type TaskAction,
} from "@/composer/task-lanes"
import { focusDropped, useAnnouncer } from "#web/composer/use-announcer"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuShortcut, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Textarea } from "#web/components/ui/textarea"
import { controlsOf, shownTaskQueue, StoreContext, taskMovesFull, useApp, type TaskNotice } from "@/store"

const CHANGE_FAILED = "Could not change the waiting guidance."
const KEYBOARD_HELP =
  "Up and Down move between messages. Alt+Up and Alt+Down reorder. Period opens the actions. Escape returns to the message box."
const MENU_KEYS = new Set([".", "Enter"])
const STEPS: Record<string, -1 | 1> = { ArrowUp: -1, ArrowDown: 1 }
const ACTION_KEYS: Partial<Record<TaskAction, string>> = { edit: "E", replace: "R", delete: "D" }
const KEY_ACTIONS: Record<string, TaskAction> = { e: "edit", r: "replace", d: "delete", Delete: "delete" }

function rowMeta(item: TrayItem): string | null {
  if (item.editing) return EDITING_TEXT
  return item.fromAgent ? FROM_AGENT_TEXT : null
}

/** The guidance task `taskId` has waiting, over its message box: the
 * person's own to edit, reorder, promote or delete, and the agent's to read.
 * A drag or a reorder key moves guidance one place at a time. Escape, and an
 * editor closing once its row is gone, give focus back through `returnFocus`. */
export function GuidanceTray({
  sessionId,
  taskId,
  ready,
  returnFocus,
}: {
  sessionId: string
  taskId: string
  ready: boolean
  returnFocus: () => void
}) {
  const queue = useApp((state) => shownTaskQueue(controlsOf(state, sessionId), taskId))
  const notice = useApp((state) => {
    const shown = controlsOf(state, sessionId).taskNotice
    return shown?.taskId === taskId ? shown : null
  })
  const patchControls = useApp((state) => state.patchControls)
  const [spoken, announce] = useAnnouncer()
  useEffect(() => {
    if (notice !== null) announce(notice.text)
  }, [notice])
  const dismiss = () => patchControls(sessionId, { taskNotice: null })
  const noticeRow = notice && <Notice notice={notice} dismiss={dismiss} />
  const live = (
    <p className="sr-only" role="status" aria-atomic data-testid="guidance-announcement">
      {spoken}
    </p>
  )
  if (queue === null || queue.items.length === 0)
    return (
      <>
        {live}
        {noticeRow}
      </>
    )
  return (
    <section className="flex flex-col gap-1" aria-label={GUIDANCE_TRAY_LABEL} data-testid="guidance-tray">
      {live}
      <TrayBody sessionId={sessionId} taskId={taskId} queue={queue} ready={ready} notice={noticeRow} announce={announce} returnFocus={returnFocus} />
    </section>
  )
}

function Notice({ notice, dismiss }: { notice: TaskNotice; dismiss: () => void }) {
  return (
    <div className="flex items-center gap-1 px-1 text-xs text-muted-foreground" data-testid="guidance-notice">
      <p className="min-w-0 flex-1">{notice.text}</p>
      <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" aria-label={DISMISS_LABEL} onClick={dismiss}>
        <XIcon />
      </Button>
    </div>
  )
}

function TrayBody({
  sessionId,
  taskId,
  queue,
  ready,
  notice,
  announce,
  returnFocus,
}: {
  sessionId: string
  taskId: string
  queue: OwnerQueue
  ready: boolean
  notice: ReactNode
  announce: (text: string) => void
  returnFocus: () => void
}) {
  const editing = useApp((state) => {
    const edit = controlsOf(state, sessionId).taskEdit
    return edit?.taskId === taskId ? edit.id : null
  })
  const full = useApp((state) => taskMovesFull(controlsOf(state, sessionId), taskId))
  const changeTaskQueue = useApp((state) => state.changeTaskQueue)
  const moveTaskGuidance = useApp((state) => state.moveTaskGuidance)
  const editTaskGuidance = useApp((state) => state.editTaskGuidance)
  const patchControls = useApp((state) => state.patchControls)
  const store = useContext(StoreContext)!
  const helpId = useId()
  const list = useRef<HTMLDivElement>(null)
  const wasEditing = useRef<string | null>(null)
  const [focused, setFocused] = useState<number | null>(null)
  const [menu, setMenu] = useState<number | null>(null)
  const drag = useQueueDrag({
    list,
    items: queue.items,
    resolve: (id, section, slot) => dropTarget(queue.items, id, section, slot, { place: true }),
    drop: (id, target) => {
      const queueMove = moveOf(queue.items, id, target)
      if (queueMove) void move(queueMove)
    },
  })
  const sections = traySections(queue.items)
  const rows = sections.flatMap((section) => section.items)
  const roving = rows.find((item) => item.id === focused) ?? rows[0]
  const together = offersTaskTogether(queue.items)

  const rowElement = (id: number) => list.current?.querySelector<HTMLElement>(`[${ROW_ATTRIBUTE}="${id}"]`)

  useLayoutEffect(() => {
    const closed = wasEditing.current
    wasEditing.current = editing
    if (closed === null || editing !== null || !focusDropped()) return
    const item = rows.find((row) => guidanceIdOf(row.id) === closed)
    const row = item && rowElement(item.id)
    if (row) row.focus()
    else returnFocus()
  }, [editing])

  /** Runs a change, and once it applied says where row `id` now waits. */
  async function guarded(work: () => Promise<boolean>, id?: number) {
    try {
      const applied = await work()
      const shown = shownTaskQueue(controlsOf(store.getState(), sessionId), taskId)
      const position = applied && id !== undefined && shown ? positionText(shown.items, id) : null
      if (position) announce(position)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : CHANGE_FAILED)
    }
  }

  const change = (taskChange: TaskQueueChange, row?: number) => guarded(() => changeTaskQueue(sessionId, taskId, taskChange), row)

  function move(queueMove: QueueMove) {
    if (full) return patchControls(sessionId, { taskNotice: { taskId, text: MOVES_WAIT_TEXT } })
    return guarded(() => moveTaskGuidance(sessionId, taskId, queueMove), queueMove.id)
  }

  function step(item: TrayItem, up: boolean) {
    if (stepPlace(queue.items, item.id, up) !== undefined) return move({ kind: "step", id: item.id, up })
  }

  function run(action: TaskAction, item: TrayItem) {
    const id = guidanceIdOf(item.id)
    if (id === undefined) return
    switch (action) {
      case "edit":
        return editTaskGuidance(sessionId, taskId, id)
      case "up":
      case "down":
        return step(item, action === "up")
      case "replace":
        return change({ kind: "replace", id }, item.id)
      case "delete":
        return change({ kind: "remove", id })
    }
  }

  function onRowKeyDown(event: KeyboardEvent<HTMLLIElement>, item: TrayItem, actions: TaskAction[]) {
    if (event.target !== event.currentTarget || event.ctrlKey || event.metaKey) return
    const direction = STEPS[event.key]
    const reorder = event.altKey || event.shiftKey
    if (reorder && !direction) return
    let handled = true
    if (direction && reorder) {
      if (actions.includes(direction < 0 ? "up" : "down")) void step(item, direction < 0)
    } else if (direction) rowElement(rows[rows.indexOf(item) + direction]?.id ?? item.id)?.focus()
    else if (event.key === "Home") rowElement(rows[0].id)?.focus()
    else if (event.key === "End") rowElement(rows[rows.length - 1].id)?.focus()
    else if (event.key === "Escape") returnFocus()
    else if (MENU_KEYS.has(event.key)) {
      handled = actions.length > 0
      if (handled) setMenu(item.id)
    } else {
      const action = KEY_ACTIONS[event.key]
      handled = action !== undefined && actions.includes(action)
      if (handled) void run(action, item)
    }
    if (handled) event.preventDefault()
  }

  return (
    <div className="queue-tray" onClickCapture={drag.onClickCapture} onPointerDownCapture={drag.onPointerDownCapture}>
      <div className="queue-header">
        <h3 className="text-sm font-medium">
          {GUIDANCE_TRAY_LABEL} <span className="text-muted-foreground">· {queue.items.length}</span>
        </h3>
        {together && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="ml-auto aria-pressed:bg-accent aria-pressed:text-accent-foreground pointer-coarse:min-h-11"
            disabled={!ready}
            aria-pressed={queue.delivery === "batch"}
            title={TASK_DELIVERY_TIPS[queue.delivery]}
            onClick={() => void change({ kind: "delivery", delivery: otherDelivery(queue.delivery) })}
          >
            {TOGETHER_LABEL}
          </Button>
        )}
      </div>
      <p id={helpId} className="sr-only">
        {KEYBOARD_HELP}
      </p>
      {notice}
      <div ref={list} className="queue-list" data-sorting={drag.dragging ? "" : undefined} data-refused={drag.dragging && drag.dragging.target === null ? "" : undefined}>
        {drag.dragging?.slot && (
          <div className="queue-drop-slot" style={{ top: drag.dragging.slot.top, height: drag.dragging.slot.bottom - drag.dragging.slot.top }} />
        )}
        {sections.map(({ section, items }) => (
          <div key={section} {...{ [SECTION_ATTRIBUTE]: section }} className="queue-section" role="group" aria-label={SECTION_NAMES[section]}>
            <h4 className="queue-section-name">{sectionHeading(section, items.length)}</h4>
            <ol className="flex flex-col gap-1">
              {items.map((item) => {
                const id = guidanceIdOf(item.id)
                if (editing !== null && editing === id) return <EditRow key={item.id} sessionId={sessionId} row={item.id} />
                const actions = ready ? taskActions(queue.items, item) : []
                const draggable = ready && runOf(queue.items, item.id).length > 0
                const meta = rowMeta(item)
                return (
                  <li
                    key={item.id}
                    {...{ [ROW_ATTRIBUTE]: item.id }}
                    className="queue-row"
                    data-testid="task-guidance"
                    data-lane={item.lane}
                    data-from-agent={item.fromAgent ? "" : undefined}
                    tabIndex={item === roving ? 0 : -1}
                    aria-label={meta === null ? item.summary : `${item.summary}. ${meta}`}
                    aria-describedby={helpId}
                    onFocus={(event) => event.target === event.currentTarget && setFocused(item.id)}
                    onKeyDown={(event) => onRowKeyDown(event, item, actions)}
                  >
                    <span className="queue-grip" aria-hidden data-draggable={draggable ? "" : undefined} {...(draggable ? drag.grip(item.id) : {})}>
                      {draggable && <GripVerticalIcon className="size-4" />}
                    </span>
                    <div className="queue-row-body">
                      <p className="line-clamp-2 whitespace-pre-wrap" data-testid="guidance-text">
                        {item.summary}
                      </p>
                      {meta !== null && <p className="queue-row-meta">{meta}</p>}
                    </div>
                    {actions.length > 0 && (
                      <DropdownMenu open={menu === item.id} onOpenChange={(open) => setMenu(open ? item.id : null)}>
                        <DropdownMenuTrigger asChild>
                          <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" tabIndex={-1} aria-label={GUIDANCE_ROW_MENU_LABEL}>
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
                          {actions.map((action) => (
                            <DropdownMenuItem
                              key={action}
                              className="pointer-coarse:min-h-11"
                              variant={action === "delete" ? "destructive" : "default"}
                              onSelect={() => void run(action, item)}
                            >
                              {TASK_ACTION_LABELS[action]}
                              {ACTION_KEYS[action] && <DropdownMenuShortcut aria-hidden>{ACTION_KEYS[action]}</DropdownMenuShortcut>}
                            </DropdownMenuItem>
                          ))}
                        </DropdownMenuContent>
                      </DropdownMenu>
                    )}
                  </li>
                )
              })}
            </ol>
            {items.length === 0 && <div {...{ [AREA_ATTRIBUTE]: "" }} className="queue-drop-area" />}
          </div>
        ))}
      </div>
    </div>
  )
}

/** Guidance open for editing in its row, which Save puts back in its place.
 * What the person types lives in the store, so it outlives the row. */
function EditRow({ sessionId, row }: { sessionId: string; row: number }) {
  const text = useApp((state) => controlsOf(state, sessionId).taskEdit?.text ?? "")
  const setTaskEditText = useApp((state) => state.setTaskEditText)
  const saveTaskEdit = useApp((state) => state.saveTaskEdit)
  const cancelTaskEdit = useApp((state) => state.cancelTaskEdit)
  const [saving, setSaving] = useState(false)
  async function save() {
    setSaving(true)
    try {
      await saveTaskEdit(sessionId)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : CHANGE_FAILED)
    } finally {
      setSaving(false)
    }
  }
  return (
    <li {...{ [ROW_ATTRIBUTE]: row }} className="queue-row flex-col items-stretch" aria-current="true" data-testid="task-guidance-editor">
      <Textarea
        aria-label={TASK_ACTION_LABELS.edit}
        value={text}
        autoFocus
        className="min-h-11 text-base md:text-sm"
        onChange={(event) => setTaskEditText(sessionId, event.target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Escape") return
          event.preventDefault()
          event.stopPropagation()
          cancelTaskEdit(sessionId)
        }}
      />
      <div className="flex gap-2">
        <Button type="button" size="sm" className="min-h-11 md:min-h-8" disabled={saving || !text.trim()} onClick={() => void save()}>
          {EDIT_SAVE}
        </Button>
        <Button type="button" size="sm" variant="outline" className="min-h-11 md:min-h-8" onClick={() => cancelTaskEdit(sessionId)}>
          {EDIT_CANCEL}
        </Button>
      </div>
    </li>
  )
}
