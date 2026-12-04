import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { SELF_NODE } from "@/lib/node"
import { CAUDRA_SPLIT, CaudraPanel } from "./caudra-panel"
import type { HostedWorkbench } from "./editors"
import type { CaudraMount } from "@/workbench/schema"
import { mountInApp, unmountAll } from "./source-control/testing"

const CONFIG: CaudraMount = { kind: "config", id: "caudra.config", root: "/home/me/.config/caudra" }
const PLANS: CaudraMount = { kind: "plans", id: "caudra.plans.w1", root: "/state/projects/app/plans" }
const MEMORIES: CaudraMount = { kind: "memories", id: "caudra.memories.w1", root: "/state/projects/app/memories" }
const SCRATCH: CaudraMount = { kind: "scratch", id: "caudra.scratch.w1", root: "/tmp/caudra/app" }
const DOWNLOADS: CaudraMount = { kind: "downloads", id: "caudra.downloads.w1", root: "/state/browser/project-downloads/app" }
const STORED_SPLIT = `react-resizable-panels:${CAUDRA_SPLIT}`
const SAVED_PLANS_SIZE = 55
const OTHER_SIZE = (100 - SAVED_PLANS_SIZE) / 4

afterEach(() => { unmountAll(); localStorage.clear() })

async function mount(mounts: CaudraMount[]) {
  const hosted = { worktree: { id: "w1", root: "/repo", node: SELF_NODE }, client: { worktreeId: "w1", caudraMounts: async () => ({ mounts }) }, workbench: {} } as unknown as HostedWorkbench
  const { store } = await mountInApp(<CaudraPanel hosted={hosted} shown />)
  await act(async () => store.setState({ connection: "online" }))
  return store
}

const headers = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="caudra-files"] button[aria-expanded]')]

test("Caudra's folders stack in the order the server lists them, and Config stays out when the server leaves it out", async () => {
  await mount([PLANS, MEMORIES, SCRATCH])

  expect(headers().map(button => button.textContent)).toEqual(["Plans", "Memories", "Scratch"])
})

test("the split between Caudra's folders comes back as it was saved", async () => {
  localStorage.setItem(STORED_SPLIT, JSON.stringify({ config: OTHER_SIZE, plans: SAVED_PLANS_SIZE, memories: OTHER_SIZE, scratch: OTHER_SIZE, downloads: OTHER_SIZE }))
  await mount([CONFIG, PLANS, MEMORIES, SCRATCH, DOWNLOADS])

  expect(headers().map(button => button.textContent)).toEqual(["Config", "Plans", "Memories", "Scratch", "Downloads"])
  expect(document.querySelector<HTMLElement>('[data-panel][id="plans"]')!.style.flexGrow).toBe(String(SAVED_PLANS_SIZE))
})

