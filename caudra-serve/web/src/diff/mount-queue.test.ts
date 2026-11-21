import { expect, test } from "bun:test"

import { MountQueue, type FrameClock } from "./mount-queue"

/** Frames that run only when a test says so. */
function frames() {
  const pending = new Set<() => void>()
  const clock: FrameClock = run => {
    pending.add(run)
    return () => pending.delete(run)
  }
  const tick = () => {
    const runs = [...pending]
    pending.clear()
    for (const run of runs) run()
  }
  return { clock, tick, pending }
}

function waiters(queue: MountQueue, distances: Record<string, number>, granted: string[]) {
  return Object.fromEntries(Object.keys(distances).map(name =>
    [name, queue.enqueue(() => distances[name]!, () => granted.push(name))]))
}

/** Runs a frame, then withdraws whoever it granted, as a committed mount does. */
function tickAndSettle(tick: () => void, withdraw: Record<string, () => void>, granted: string[]) {
  const before = granted.length
  tick()
  for (const name of granted.slice(before)) withdraw[name]!()
}

test.each([
  ["the one in view, then the nearer", { below: 900, shown: 0, above: 300 }, ["shown", "above", "below"]],
  ["in the order they came, all in view", { first: 0, second: 0, third: 0 }, ["first", "second", "third"]],
])("waiters mount one a frame, %s", (_, distances, order) => {
  const { clock, tick } = frames()
  const granted: string[] = []
  const withdraw = waiters(new MountQueue(clock), distances, granted)
  for (const [frame] of order.entries()) {
    tickAndSettle(tick, withdraw, granted)
    expect(granted).toEqual(order.slice(0, frame + 1))
  }
})

test("the next waiter waits for the granted one to settle, then for a frame", () => {
  const { clock, tick, pending } = frames()
  const granted: string[] = []
  const withdraw = waiters(new MountQueue(clock), { first: 0, second: 0 }, granted)
  tick()
  tick()
  expect(granted).toEqual(["first"])
  expect(pending.size).toBe(0)
  withdraw.first!()
  withdraw.first!()
  expect(granted).toEqual(["first"])
  tick()
  expect(granted).toEqual(["first", "second"])
})

test("each frame measures again, so a scroll reorders who waits", () => {
  const { clock, tick } = frames()
  const granted: string[] = []
  const distances = { up: 0, middle: 200, down: 400 }
  const withdraw = waiters(new MountQueue(clock), distances, granted)
  tickAndSettle(tick, withdraw, granted)
  distances.down = 0
  tickAndSettle(tick, withdraw, granted)
  expect(granted).toEqual(["up", "down"])
})

test("a withdrawn waiter never mounts, and an empty queue asks for no frame", () => {
  const { clock, tick, pending } = frames()
  const granted: string[] = []
  const queue = new MountQueue(clock)
  const withdraw = waiters(queue, { gone: 0, kept: 100 }, granted)
  withdraw.gone!()
  tickAndSettle(tick, withdraw, granted)
  expect(granted).toEqual(["kept"])
  expect(pending.size).toBe(0)
  queue.enqueue(() => 0, () => granted.push("late"))()
  expect(pending.size).toBe(0)
})

test("a held queue grants nothing until every hold lets go", () => {
  const { clock, tick, pending } = frames()
  const granted: string[] = []
  const queue = new MountQueue(clock)
  const first = queue.hold()
  const second = queue.hold()
  waiters(queue, { near: 0, far: 100 }, granted)
  tick()
  first()
  first()
  tick()
  expect(granted).toEqual([])
  expect(pending.size).toBe(0)
  second()
  tick()
  expect(granted).toEqual(["near"])
})
