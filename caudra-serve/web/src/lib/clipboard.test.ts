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
