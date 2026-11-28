import { afterEach, expect, mock, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { MAX_NOTE_CHARS } from "@/annotate/sidecar"
import { NOTES, NOTE_PLACEHOLDER, NotesList, deleteNoteLabel, goNoteLabel, noteLabel, type ListedNote, type NoteAction } from "./notes-list"

const LISTED: ListedNote<string>[] = [
  { id: "n1", text: "logo too small", target: "120×40 at (10, 10)" },
  { id: "n2", target: "300×80 at (10, 200)" },
  { id: "n3", text: "footer overlaps", target: "640×60 at (0, 420)" },
]
const EDITED_TEXT = "logo 2× larger"
const SHOW = "Show"
const roots: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** The list over notes that take every edit `save` and `remove` take, as the image tab keeps them. */
function Listed({ save, remove, onActive, readOnly, go }: {
  save: (id: string, text: string) => Promise<boolean>
  remove: (id: string) => Promise<boolean>
  onActive: (id: string | null) => void
  readOnly: boolean
  go?: NoteAction<string>
}) {
  const [notes, setNotes] = useState(LISTED)
  return (
    <NotesList
      notes={notes}
      summarize={(target) => target}
      readOnly={readOnly}
      save={async (id, text) => {
        const saved = await save(id, text)
        if (saved) setNotes((current) => current.map((note) => (note.id === id ? { ...note, text } : note)))
        return saved
      }}
      remove={async (id) => {
        const removed = await remove(id)
        if (removed) setNotes((current) => current.filter((note) => note.id !== id))
        return removed
      }}
      onActive={onActive}
      go={go}
    />
  )
}

async function mount({ saves = true, removes = true, readOnly = false, go = false } = {}) {
  const save = mock(async (_id: string, _text: string) => saves)
  const remove = mock(async (_id: string) => removes)
  const onActive = mock((_id: string | null) => {})
  const run = mock((_note: ListedNote<string>) => {})
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  await act(async () => root.render(<Listed save={save} remove={remove} onActive={onActive} readOnly={readOnly} go={go ? { label: SHOW, run } : undefined} />))
  return { save, remove, onActive, run }
}

const field = (number: number) => document.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${noteLabel(number)}"]`)!
const fields = () => [...document.querySelectorAll("textarea")].map((element) => element.getAttribute("aria-label"))
const deleteButton = (number: number) => document.querySelector<HTMLButtonElement>(`button[aria-label="${deleteNoteLabel(number)}"]`)
const goButton = (number: number) => document.querySelector<HTMLButtonElement>(`button[aria-label="${goNoteLabel(SHOW, number)}"]`)
const focused = () => document.activeElement?.getAttribute("aria-label") ?? document.activeElement?.textContent
async function type(number: number, text: string) {
  await act(async () => {
    field(number).focus()
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field(number), text)
    field(number).dispatchEvent(new Event("input", { bubbles: true }))
  })
}
const leave = (number: number) => act(async () => field(number).blur())
const remove = (number: number) => act(async () => deleteButton(number)!.click())

test("each note is a field named by its number, described by where it points, and held to the note limit", async () => {
  await mount()
  const section = document.querySelector("section")!
  expect(document.getElementById(section.getAttribute("aria-labelledby")!)?.textContent).toBe(NOTES)
  expect(fields()).toEqual(LISTED.map((_note, index) => noteLabel(index + 1)))
  for (const [index, note] of LISTED.entries()) {
    const shown = field(index + 1)
    expect(document.getElementById(shown.getAttribute("aria-describedby")!)?.textContent).toBe(note.target)
    expect([shown.value, shown.maxLength, shown.placeholder]).toEqual([note.text ?? "", MAX_NOTE_CHARS, NOTE_PLACEHOLDER])
    expect(deleteButton(index + 1)).not.toBeNull()
  }
  expect(section.querySelector("li > [aria-hidden]")?.textContent).toBe("1")
})

test("leaving a field saves its text once, and only when it changed", async () => {
  const { save } = await mount()
  await type(1, LISTED[0]!.text!)
  await leave(1)
  expect(save).not.toHaveBeenCalled()

  await type(1, EDITED_TEXT)
  await leave(1)
  await act(async () => field(1).focus())
  await leave(1)
  expect(save.mock.calls).toEqual([["n1", EDITED_TEXT]])
  expect(field(1).value).toBe(EDITED_TEXT)
})

test("a text the notes file refused stays in its field and saves again when it is next left", async () => {
  const { save } = await mount({ saves: false })
  await type(2, EDITED_TEXT)
  await leave(2)
  expect(field(2).value).toBe(EDITED_TEXT)

  await act(async () => field(2).focus())
  await leave(2)
  expect(save.mock.calls).toEqual([["n2", EDITED_TEXT], ["n2", EDITED_TEXT]])
})

test("deleting a note hands the focus to the field that takes its place, and the last note's to the heading", async () => {
  await mount()
  await remove(3)
  expect(fields()).toEqual([noteLabel(1), noteLabel(2)])
  expect(focused()).toBe(noteLabel(2))

  await remove(1)
  expect(field(1).value).toBe("")
  expect(focused()).toBe(noteLabel(1))

  await remove(1)
  expect(fields()).toEqual([])
  expect(focused()).toBe(NOTES)
})

test("a delete the notes file refused keeps the note and leaves the focus alone", async () => {
  const { remove: refused } = await mount({ removes: false })
  await act(async () => deleteButton(2)!.focus())
  await remove(2)
  expect(refused.mock.calls).toEqual([["n2"]])
  expect(fields()).toHaveLength(LISTED.length)
  expect(focused()).toBe(deleteNoteLabel(2))
})

test("pointing at a note or focusing its field makes it the active one until it is left", async () => {
  const { onActive } = await mount()
  const row = (number: number) => field(number).closest("li")!
  const last = () => onActive.mock.calls.at(-1)?.[0]

  await act(async () => void row(1).dispatchEvent(new PointerEvent("pointerover", { bubbles: true })))
  expect([last(), row(1).dataset.active]).toEqual(["n1", "true"])
  await act(async () => void row(1).dispatchEvent(new PointerEvent("pointerout", { bubbles: true, relatedTarget: document.body })))
  expect(last()).toBeNull()

  await act(async () => field(3).focus())
  expect(last()).toBe("n3")
  await leave(3)
  expect(last()).toBeNull()
})

test("read-only notes keep their text readable, with no placeholder and nothing to delete", async () => {
  await mount({ readOnly: true })
  expect(LISTED.map((_note, index) => [field(index + 1).readOnly, field(index + 1).placeholder])).toEqual(LISTED.map(() => [true, ""]))
  expect(deleteButton(1)).toBeNull()
})

test.each([
  ["notes", false],
  ["read-only notes", true],
])("%s with a go action hand a note to it when its button is pressed, never when it is pointed at or focused", async (_case, readOnly) => {
  const { run, onActive } = await mount({ readOnly, go: true })
  expect(LISTED.map((_note, index) => goButton(index + 1)?.textContent)).toEqual(LISTED.map(() => SHOW))

  await act(async () => void goButton(2)!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true })))
  await act(async () => goButton(2)!.focus())
  expect([onActive.mock.calls.at(-1)?.[0], focused()]).toEqual(["n2", goNoteLabel(SHOW, 2)])
  expect(run).not.toHaveBeenCalled()

  await act(async () => goButton(2)!.click())
  expect(run.mock.calls).toEqual([[LISTED[1]!]])
})
