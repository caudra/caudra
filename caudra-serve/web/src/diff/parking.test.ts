import { expect, test } from "bun:test"

import { Parking, type Ticker } from "./parking"

function ticks() {
  const running = new Set<() => void>()
  const ticker: Ticker = run => {
    running.add(run)
    return () => running.delete(run)
  }
  const tick = () => { for (const run of [...running]) run() }
  return { ticker, tick, running }
}

function host() {
  const element = document.createElement("div")
  document.body.append(element)
  return element
}

test("a parked editor outlives the sweep while its host stays in the document, and dies once it leaves", () => {
  const { ticker, tick, running } = ticks()
  const parking = new Parking(ticker)
  const destroyed: string[] = []
  const kept = host()
  const gone = host()
  parking.park(kept, () => destroyed.push("kept"))
  parking.park(gone, () => destroyed.push("gone"))
  tick()
  expect(destroyed).toEqual([])
  gone.remove()
  tick()
  expect(destroyed).toEqual(["gone"])
  kept.remove()
  tick()
  expect(destroyed).toEqual(["gone", "kept"])
  expect(running.size).toBe(0)
})

test("an editor taken back is never destroyed, and an empty lot stops sweeping", () => {
  const { ticker, tick, running } = ticks()
  const parking = new Parking(ticker)
  const destroyed: string[] = []
  const element = host()
  const reclaim = parking.park(element, () => destroyed.push("taken"))
  expect(running.size).toBe(1)
  reclaim()
  expect(running.size).toBe(0)
  element.remove()
  tick()
  expect(destroyed).toEqual([])
})
