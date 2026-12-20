import { expect, test } from "bun:test"

import { combinePresets, OFFLINE_POLICY, policyOf, selectedPresets } from "@/computers/firewall"
import { dropShortcut, keepShortcut, MAX_SHORTCUTS, readShortcuts, type LaunchShortcut } from "@/computers/shortcuts"
import { testNodeId } from "@/test/ids"

const KEY = "caudra-disposable-shortcuts"
const SHORTCUT: LaunchShortcut = {
  name: "Python sandbox",
  node: testNodeId("linked"),
  source: "template:python@3",
  view: "desktop",
  minutes: 60,
  size: { cpus: 2, memory_mib: 4096, disk_gib: 16 },
  home_gib: 8,
  firewall: policyOf("restricted", [{ destination: "pypi.org", protocol: "tcp", port: 443, subdomains: false }]),
}

function memory(initial: string | null = null) {
  const kept = new Map<string, string>(initial === null ? [] : [[KEY, initial]])
  return { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => void kept.set(key, value), raw: () => kept.get(KEY) }
}

test("a kept shortcut reads back first, replacing one of the same name", () => {
  const storage = memory()
  keepShortcut(storage, { ...SHORTCUT, name: "Offline", firewall: OFFLINE_POLICY })
  keepShortcut(storage, SHORTCUT)
  expect(keepShortcut(storage, { ...SHORTCUT, name: " Python sandbox ", minutes: 15 })).toEqual([{ ...SHORTCUT, minutes: 15 }, { ...SHORTCUT, name: "Offline", firewall: OFFLINE_POLICY }])
  expect(readShortcuts(storage).map((shortcut) => shortcut.name)).toEqual([SHORTCUT.name, "Offline"])
})

test("a shortcut keeps reviewed rules and versions but never consent when a preset changes", () => {
  const storage = memory()
  const presets = [{ id: "development", version: 1 }]
  const newer = { id: "development", version: 2, name: "Development", policy: { ...policyOf("internet", []), version: 1 as const } }
  const entry = { ...SHORTCUT, presets, consented: true }
  keepShortcut(storage, entry)
  const saved = readShortcuts(storage)[0]!
  expect(saved).toEqual({ ...SHORTCUT, presets })
  expect(selectedPresets([newer], saved.presets!, saved.firewall)).toBeNull()
  expect(selectedPresets([{ ...newer, version: 1 }], saved.presets!, saved.firewall)).toBeNull()
  expect(combinePresets([newer])).not.toEqual(saved.firewall)
})

test("at most the newest shortcuts are kept", () => {
  const storage = memory()
  for (let index = 0; index <= MAX_SHORTCUTS; index++) keepShortcut(storage, { ...SHORTCUT, name: `n${index}` })
  const kept = readShortcuts(storage)
  expect(kept).toHaveLength(MAX_SHORTCUTS)
  expect(kept[0]!.name).toBe(`n${MAX_SHORTCUTS}`)
})

test("a dropped shortcut is gone and the rest stay", () => {
  const storage = memory()
  keepShortcut(storage, { ...SHORTCUT, name: "Other" })
  keepShortcut(storage, SHORTCUT)
  expect(dropShortcut(storage, SHORTCUT.name).map((shortcut) => shortcut.name)).toEqual(["Other"])
})

test.each([
  ["no shortcuts", null],
  ["unreadable JSON", "{"],
  ["something other than a list", JSON.stringify({ name: "x" })],
])("%s read as none", (_case, raw) => {
  expect(readShortcuts(memory(raw))).toEqual([])
})

test("an entry this build can't read is left out, and none keeps a command", () => {
  const raw = JSON.stringify([{ ...SHORTCUT, view: "task", command: ["rm", "-rf", "/"] }, { ...SHORTCUT, command: ["ls"] }])
  expect(readShortcuts(memory(raw))).toEqual([SHORTCUT])
  const storage = memory()
  keepShortcut(storage, { ...SHORTCUT, command: ["ls"] } as LaunchShortcut)
  expect(storage.raw()).not.toContain("command")
})
