import { Text, View } from "react-native"

import { panelTitle, TODO_STATUS_LABELS, type Todo, type TodoStatus } from "@/chat/todos/model"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const TEXT_CLASSES: Record<TodoStatus, string> = {
  pending: "text-foreground",
  in_progress: "font-medium text-foreground",
  completed: "text-muted-foreground",
  cancelled: "text-muted-foreground line-through",
}

/** One step beside its status. */
export function TodoRow({ todo }: { todo: Todo }) {
  return (
    <View accessible accessibilityLabel={`${TODO_STATUS_LABELS[todo.status]}: ${todo.content}`} className="flex-row items-start gap-2">
      <Icon icon={icons.todo[todo.status]} size="sm" className={todo.status === "in_progress" ? "text-primary" : "text-muted-foreground"} />
      <Text className={`min-w-0 flex-1 text-sm ${TEXT_CLASSES[todo.status]}`}>{todo.content}</Text>
    </View>
  )
}

/** The todo list of the session, or of its child `task`, each step beside
 * its status, under `title` where `items` are only part of the list. */
export function TodoSheet({ items, task, title, onClose }: { items: readonly Todo[]; task: string | null; title?: string; onClose: () => void }) {
  return (
    <BottomSheet testID="todo-sheet" visible onClose={onClose} header={<SheetTitle>{title ?? panelTitle(items, task)}</SheetTitle>}>
      <View testID="todo-list" className="gap-2">
        {items.map((todo, index) => (
          <TodoRow key={index} todo={todo} />
        ))}
      </View>
    </BottomSheet>
  )
}
