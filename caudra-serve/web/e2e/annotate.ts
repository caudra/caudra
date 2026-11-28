import { expect, type Page } from "@playwright/test"

import { UNSCRIPTED_REPLY } from "./model"

export type Point = { x: number; y: number }
export type Block = { type: string; text?: string; data?: string; mimeType?: string; resource?: { uri: string; text?: string; blob?: string; mimeType?: string } }

/** Every prompt the page sends, as the blocks it sends. */
export function recordPrompts(page: Page) {
  const prompts: Block[][] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    if (typeof payload !== "string" || !payload.includes("session/prompt")) return
    const frame = JSON.parse(payload)
    if (frame.method === "session/prompt") prompts.push(frame.params.prompt)
  }))
  return prompts
}

/** Sends `text` from the composer and answers the blocks of the prompt that carried it. */
export async function send(page: Page, prompts: Block[][], text: string) {
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  await expect(page.getByTestId("agent-message").filter({ hasText: UNSCRIPTED_REPLY })).toBeVisible()
  await expect.poll(() => prompts.find((prompt) => prompt.some((block) => block.text === text))).toBeTruthy()
  return prompts.find((prompt) => prompt.some((block) => block.text === text))!
}

/** Drags across the editor's image between two points in its pixels. */
export async function drawOnImage(page: Page, from: Point, to: Point) {
  const canvas = page.getByTestId("annotate-canvas")
  await expect(canvas).toHaveAttribute("width", /\d+/)
  const box = (await canvas.boundingBox())!
  const shown = box.width / Number(await canvas.getAttribute("width"))
  const client = (point: Point) => ({ x: box.x + point.x * shown, y: box.y + point.y * shown })
  await page.mouse.move(client(from).x, client(from).y)
  await page.mouse.down()
  await page.mouse.move(client(to).x, client(to).y, { steps: 4 })
  await page.mouse.up()
}
