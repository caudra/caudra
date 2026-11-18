import { ListChecksIcon, XIcon } from "lucide-react"
import { useLayoutEffect, useRef, type CSSProperties } from "react"

import { firstShown, focusIndex, HIDE_TODOS, MAX_VISIBLE_TODOS, panelTitle, progressText, SHOW_TODOS, TODOS, todoTip, type Todo } from "@/chat/todos/model"
import { useTodoPanel, useTodoSheet } from "#web/chat/todos/panel-setting"
import { TodoRow } from "#web/chat/todos/row"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetContent, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { CHAT_KEYS } from "#web/lib/keybindings"

/** How far the list may scroll on its own before it counts as the reader's scroll. */
const SCROLL_SLOP_PX = 1
const PANEL_ROWS = { "--todo-rows": MAX_VISIBLE_TODOS } as CSSProperties

/** The rows, which keep the step in progress in view until the reader
 * scrolls them, and again once the model moves on to another step. */
export function TodoList({ items, clipped = false }: { items: readonly Todo[]; clipped?: boolean }) {
  const list = useRef<HTMLOListElement>(null)
  const placed = useRef(0)
  const following = useRef(true)
  const focus = focusIndex(items)
  const first = firstShown(items)
  useLayoutEffect(() => {
    following.current = true
  }, [focus])
  useLayoutEffect(() => {
    const element = list.current!
    if (!following.current) return
    element.scrollTop = (element.children[first] as HTMLElement | undefined)?.offsetTop ?? 0
    placed.current = element.scrollTop
  }, [first, items])
  const scrolled = () => {
    if (Math.abs(list.current!.scrollTop - placed.current) > SCROLL_SLOP_PX) following.current = false
  }
  return (
    <ol ref={list} className="todo-list" onScroll={scrolled} data-testid="todo-list">
      {items.map((todo, index) => (
        <TodoRow key={index} todo={todo} clipped={clipped} />
      ))}
    </ol>
  )
}

/** The list pinned above the composer while the reader keeps it open. A phone shows it in a sheet instead. */
export function TodoPanel({ id, items, task }: { id: string; items: readonly Todo[]; task: string | null }) {
  const [open, setOpen] = useTodoPanel()
  const phone = usePhoneLayout()
  if (!open || phone || items.length === 0) return null
  const title = `${id}-title`
  const hide = () => {
    document.querySelector<HTMLElement>(`[aria-controls="${id}"]`)?.focus()
    setOpen(false)
  }
  return (
    <div className="todo-dock chat-lane">
      <section id={id} className="todo-panel" style={PANEL_ROWS} aria-labelledby={title} data-testid="todo-panel">
        <header className="todo-panel-head">
          <h2 id={title} className="todo-panel-title">
            {panelTitle(items, task)}
          </h2>
          <Button type="button" variant="ghost" size="icon-xs" aria-label={HIDE_TODOS} title={`${HIDE_TODOS} (${CHAT_KEYS.todos})`} onClick={hide}>
            <XIcon />
          </Button>
        </header>
        <TodoList items={items} clipped />
      </section>
    </div>
  )
}

/** The progress of the list of `source` on a status strip, which shows or
 * hides the panel `panel`, or opens the list in a sheet on a phone. */
export function TodoChip({ panel, source, items, task }: { panel: string; source: string; items: readonly Todo[]; task: string | null }) {
  const [open, setOpen] = useTodoPanel()
  const [sheet, setSheet] = useTodoSheet(source)
  const phone = usePhoneLayout()
  if (items.length === 0) return null
  const shown = phone ? sheet : open
  const hint = phone ? "" : `\n${shown ? HIDE_TODOS : SHOW_TODOS} (${CHAT_KEYS.todos})`
  return (
    <>
      <button
        type="button"
        className="todo-chip"
        aria-expanded={shown}
        aria-controls={shown ? panel : undefined}
        title={`${todoTip(items, task)}${hint}`}
        onClick={() => (phone ? setSheet(!sheet) : setOpen(!open))}
        data-testid="todo-chip"
      >
        <ListChecksIcon aria-hidden />
        <span className="sr-only">{TODOS} </span>
        {progressText(items)}
      </button>
      {phone && (
        <Sheet open={sheet} onOpenChange={setSheet}>
          <SheetContent id={panel} side="bottom" aria-describedby={undefined} className="todo-sheet" data-testid="todo-sheet">
            <SheetHeader><SheetTitle className="todo-panel-title">{panelTitle(items, task)}</SheetTitle></SheetHeader>
            <TodoList items={items} />
          </SheetContent>
        </Sheet>
      )}
    </>
  )
}
