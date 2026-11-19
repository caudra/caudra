import { expect, jest, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"

import { panelTitle, TODO_STATUS_LABELS, type Todo } from "@/chat/todos/model"
import { TodoSheet } from "~/chat/todo-sheet"

const TODOS: Todo[] = [
  { content: "Read the log", status: "completed" },
  { content: "Patch the parser", status: "in_progress" },
  { content: "Run the suite", status: "pending" },
  { content: "Rewrite the lexer", status: "cancelled" },
]
const TASK = "parser"

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

test.each([null, TASK])("the list of %s names its progress and reads each step with its status", async (task) => {
  await render(<TodoSheet items={TODOS} task={task} onClose={() => undefined} />)
  expect(screen.getByRole("header")).toHaveTextContent(panelTitle(TODOS, task))
  for (const todo of TODOS) expect(screen.getByLabelText(`${TODO_STATUS_LABELS[todo.status]}: ${todo.content}`)).toBeOnTheScreen()
})
