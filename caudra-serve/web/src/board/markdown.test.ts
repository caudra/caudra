import { describe, expect, test } from "bun:test"

import type { Board, BoardCard } from "@/board/api"
import { boardMarkdown, cardMarkdown, cardsMarkdown } from "./markdown"
import { NO_FILTER } from "./model"

const TODO = "todo"
const DONE = "done"
const MADE = "1111111aaaaaaa"
const PINNED = "2222222bbbbbbb"
const LANES = [{ id: TODO, name: "Todo", done: false }, { id: DONE, name: "Done", done: true }]
const idle = () => false

function card(id: string, lane: string, fields: Partial<BoardCard> = {}): BoardCard {
  return { id, lane, title: id, description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [], ...fields }
}

const FULL = card("Fix login", TODO, {
  description: "Safari drops the cookie.\n\n## Steps\n\n1. Open it\n",
  labels: ["bug", "ui"],
  archivedAt: 5,
  sessions: [
    { session: "s1", how: "launched", linkedAt: 1, title: "Login fix", cwd: "/repo" },
    { session: "s2", how: "manual", linkedAt: 2, title: "", cwd: "/repo" },
  ],
  refs: [
    { kind: "commit", value: MADE },
    { kind: "commit", value: PINNED },
    { kind: "branch", value: "feat/login" },
    { kind: "change_request", value: "https://github.com/team/app/pull/12" },
  ],
})

describe("cardMarkdown", () => {
  test("lists every section the card has", () => {
    expect(cardMarkdown(FULL, LANES, [{ commit: MADE, session: "s1", title: "Login fix", cwd: "/repo" }])).toBe([
      "## Fix login",
      "",
      "Lane: Todo · Labels: bug, ui · Archived",
      "",
      "Safari drops the cookie.",
      "",
      "## Steps",
      "",
      "1. Open it",
      "",
      "### Sessions",
      "",
      "- Login fix (started from this card)",
      "- Untitled session (linked)",
      "",
      "### Commits",
      "",
      "- `1111111` pinned, made in Login fix",
      "- `2222222` pinned",
      "",
      "### References",
      "",
      "- branch `feat/login`",
      "- https://github.com/team/app/pull/12",
      "",
    ].join("\n"))
  })

  test("leaves out what a bare card lacks", () => {
    expect(cardMarkdown(card("Bare", "gone"), LANES)).toBe("## Bare\n")
  })
})

test("cardsMarkdown writes each card in turn, a blank line apart", () => {
  const cards = [card("First", TODO), card("Second", DONE)]
  expect(cardsMarkdown(cards, LANES)).toBe("## First\n\nLane: Todo\n\n## Second\n\nLane: Done\n")
})

describe("boardMarkdown", () => {
  const board: Board = {
    repository: "/repo/.git",
    clock: 1,
    lanes: LANES,
    cards: [
      card("Fix login", TODO, { description: "First line\n\n  indented\n", labels: ["bug"], sessions: FULL.sessions.slice(0, 1), refs: [{ kind: "branch", value: "feat/login" }] }),
      card("Write notes", TODO),
      card("Old", DONE, { archivedAt: 3 }),
    ],
  }

  test("keeps empty lanes and indents descriptions under their card when nothing is filtered", () => {
    expect(boardMarkdown(board, "app", NO_FILTER, idle)).toBe([
      "# app board",
      "",
      "## Todo (2)",
      "",
      "- **Fix login** [bug]",
      "",
      "  First line",
      "",
      "    indented",
      "",
      "  Sessions: Login fix · References: branch `feat/login`",
      "",
      "- **Write notes**",
      "",
      "## Done (0)",
      "",
    ].join("\n"))
  })

  test("says what the filter keeps and leaves out lanes it empties", () => {
    const filter = { ...NO_FILTER, labels: ["bug"], query: " login ", session: "s1", working: true, archived: true }
    expect(boardMarkdown(board, "app", filter, session => session === "s1")).toBe([
      "# app board",
      "",
      "Filtered: label bug · query \"login\" · session Login fix · working now · including archived",
      "",
      "## Todo (1)",
      "",
      "- **Fix login** [bug]",
      "",
      "  First line",
      "",
      "    indented",
      "",
      "  Sessions: Login fix · References: branch `feat/login`",
      "",
    ].join("\n"))
  })

  test("marks archived cards it shows", () => {
    expect(boardMarkdown(board, "app", { ...NO_FILTER, archived: true }, idle)).toContain("## Done (1)\n\n- **Old** (archived)\n")
  })
})
