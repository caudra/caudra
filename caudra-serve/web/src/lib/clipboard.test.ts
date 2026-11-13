import { afterEach, beforeEach, expect, mock, test } from "bun:test"

import { copyText } from "@/lib/clipboard"

const TEXT = "copied text"
const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
const execCommand = document.execCommand

/** What a browser's copy command put on the clipboard, one entry a copy. */
let copied: string[] = []

/** A browser whose copy command sends a copy event, whatever the selection. */
function eventful() {
  return mock(() => {
    const data = new DataTransfer()
    const event = new ClipboardEvent("copy", { bubbles: true, cancelable: true, clipboardData: data })
    ;(document.activeElement ?? document.body).dispatchEvent(event)
    if (!event.defaultPrevented) return false
    copied.push(data.getData("text/plain"))
    return true
  })
}

/** A browser whose copy command copies only the selected text of the focused field, sending no event otherwise. */
function selectionOnly() {
  return mock(() => {
    const field = document.activeElement
    if (!(field instanceof HTMLTextAreaElement)) return false
    copied.push(field.value)
    return true
  })
}

/** A menu holding `item`, which takes focus back to it from anywhere outside, as an open Radix menu does. */
function trap(item: HTMLElement, holder: HTMLElement) {
  document.body.append(holder)
  holder.append(item)
  item.focus()
  const back = (event: FocusEvent) => {
    if (!holder.contains(event.target as Node)) item.focus()
  }
  document.addEventListener("focusin", back)
  return () => document.removeEventListener("focusin", back)
}

beforeEach(() => {
  copied = []
  Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true })
})

afterEach(() => {
  if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
  else Reflect.deleteProperty(navigator, "clipboard")
  document.execCommand = execCommand
  document.body.innerHTML = ""
})

test("without the clipboard API it copies through the copy event, and the focus never moves", async () => {
  const input = document.createElement("input")
  document.body.append(input)
  input.focus()
  const moves: string[] = []
  input.addEventListener("blur", () => moves.push("blur"))
  const selected = mock((_: Event) => undefined)
  input.addEventListener("copy", selected)
  document.execCommand = eventful()

  await copyText(TEXT)

  expect(copied).toEqual([TEXT])
  expect(moves).toEqual([])
  expect(selected).not.toHaveBeenCalled()
  expect(document.activeElement).toBe(input)
})

test("a browser that copies only a selection copies through a hidden field and gives focus back", async () => {
  const input = document.createElement("input")
  document.body.append(input)
  input.focus()
  document.execCommand = selectionOnly()

  await copyText(TEXT)

  expect(copied).toEqual([TEXT])
  expect(document.querySelector("textarea")).toBeNull()
  expect(document.activeElement).toBe(input)
})

test("from an item of an open menu the hidden field goes inside the menu", async () => {
  const menu = document.createElement("div")
  menu.setAttribute("role", "menu")
  const item = document.createElement("button")
  const release = trap(item, menu)
  document.execCommand = selectionOnly()
  try {
    await copyText(TEXT)
  } finally {
    release()
  }
  expect(copied).toEqual([TEXT])
  expect(menu.querySelector("textarea")).toBeNull()
  expect(document.activeElement).toBe(item)
})

test("a hidden field that loses the focus copies nothing, so the copy rejects", async () => {
  const release = trap(document.createElement("button"), document.createElement("div"))
  document.execCommand = selectionOnly()
  try {
    await expect(copyText(TEXT)).rejects.toThrow()
  } finally {
    release()
  }
  expect(copied).toEqual([])
  expect(document.querySelector("textarea")).toBeNull()
})

test("a browser that refuses the copy rejects", async () => {
  document.execCommand = mock(() => false)
  await expect(copyText(TEXT)).rejects.toThrow()
  expect(document.querySelector("textarea")).toBeNull()
})

test("the clipboard API is used where the page has it", async () => {
  const writeText = mock(async (_: string) => {})
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true })
  await copyText(TEXT)
  expect(writeText).toHaveBeenCalledWith(TEXT)
})
