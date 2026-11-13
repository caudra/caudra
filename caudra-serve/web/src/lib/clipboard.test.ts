import { afterEach, beforeEach, expect, mock, test } from "bun:test"

import { copyText } from "@/lib/clipboard"

const TEXT = "copied text"
const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
const execCommand = document.execCommand

beforeEach(() => {
  Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true })
})

afterEach(() => {
  if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
  else Reflect.deleteProperty(navigator, "clipboard")
  document.execCommand = execCommand
  document.body.innerHTML = ""
})

test("without the clipboard API it copies through a hidden field and gives focus back", async () => {
  const input = document.createElement("input")
  document.body.append(input)
  input.focus()
  const copied: string[] = []
  document.execCommand = mock(() => {
    copied.push((document.activeElement as HTMLTextAreaElement).value)
    return true
  })
  await copyText(TEXT)
  expect(copied).toEqual([TEXT])
  expect(document.querySelector("textarea")).toBeNull()
  expect(document.activeElement).toBe(input)
})

/** A menu holding `item`, which takes focus back to it from anywhere outside, as an open Radix menu does. */
function trap(item: HTMLElement, holder: HTMLElement) {
  document.body.append(holder)
  holder.append(item)
  item.focus()
  const back = (event: FocusEvent) => { if (!holder.contains(event.target as Node)) item.focus() }
  document.addEventListener("focusin", back)
  return () => document.removeEventListener("focusin", back)
}

test("from an item of an open menu it copies through a field inside the menu", async () => {
  const menu = document.createElement("div")
  menu.setAttribute("role", "menu")
  const item = document.createElement("button")
  const release = trap(item, menu)
  const copied: string[] = []
  document.execCommand = mock(() => {
    const field = document.activeElement as HTMLTextAreaElement
    copied.push(menu.contains(field) ? field.value : "")
    return true
  })
  try {
    await copyText(TEXT)
  } finally {
    release()
  }
  expect(copied).toEqual([TEXT])
  expect(menu.querySelector("textarea")).toBeNull()
  expect(document.activeElement).toBe(item)
})

test("a field that loses the focus copies nothing, so the copy rejects", async () => {
  const release = trap(document.createElement("button"), document.createElement("div"))
  document.execCommand = mock(() => true)
  try {
    await expect(copyText(TEXT)).rejects.toThrow()
  } finally {
    release()
  }
  expect(document.execCommand).not.toHaveBeenCalled()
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
