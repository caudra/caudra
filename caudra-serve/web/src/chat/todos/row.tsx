import { SquareCheckIcon, SquareDotIcon, SquareIcon, SquareXIcon, type LucideIcon } from "lucide-react"

import type { Todo, TodoStatus } from "@/chat/todos/model"
import "#web/chat/tools/tools.css"
import "#web/chat/todos/todos.css"

export const TODO_STATUS_LABELS: Record<TodoStatus, string> = {
  completed: "Done",
  in_progress: "In progress",
  pending: "To do",
  cancelled: "Cancelled",
}
/** The terminal UI's markers, `[✓]`, `[•]`, `[ ]` and `[x]`, as icons. */
const MARKS: Record<TodoStatus, LucideIcon> = {
  completed: SquareCheckIcon,
  in_progress: SquareDotIcon,
  pending: SquareIcon,
  cancelled: SquareXIcon,
}

/** One step with its status icon. A `clipped` row cuts its text to one line and shows it whole on hover. */
export function TodoRow({ todo, clipped = false }: { todo: Todo; clipped?: boolean }) {
  const Mark = MARKS[todo.status]
  return (
    <li className="todo-row" data-status={todo.status}>
      <Mark className="todo-mark" role="img" aria-label={TODO_STATUS_LABELS[todo.status]} />
      <span className="todo-text" title={clipped ? todo.content : undefined}>
        {todo.content}
      </span>
    </li>
  )
}
