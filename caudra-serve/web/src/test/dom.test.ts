import { expect, jest, test } from "bun:test"

test("a zero-delay timeout left behind by fake timers holds back no later one", async () => {
  jest.useFakeTimers()
  setTimeout(() => undefined, 0)
  jest.useRealTimers()

  expect(await new Promise<boolean>((resolve) => setTimeout(() => resolve(true), 0))).toBe(true)
})
