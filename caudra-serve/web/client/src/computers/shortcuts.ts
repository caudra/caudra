import { z } from "zod"

import { ADMIN_ACCESS_VALUES } from "@/computers/api"
import { firewallPolicySchema, presetRefSchema } from "@/computers/firewall"
import { nodeIdSchema } from "@/lib/node"
import type { TokenStorage } from "@/store/shell"

/** Where this browser keeps its launch shortcuts. Each holds only what the start sheet reviewed: never a command, a
 * name of a computer, or anything secret. */
const SHORTCUTS_KEY = "caudra-disposable-shortcuts"
export const MAX_SHORTCUTS = 20
export const MAX_SHORTCUT_NAME = 40

const shortcutSchema = z.object({
  name: z.string().trim().min(1).max(MAX_SHORTCUT_NAME),
  node: nodeIdSchema,
  /** The key of the source it starts from, as the start sheet lists it. */
  source: z.string(),
  view: z.enum(["desktop", "terminal"]),
  minutes: z.number().int().positive(),
  size: z.object({ cpus: z.number().int().positive(), memory_mib: z.number().int().positive(), disk_gib: z.number().int().positive() }),
  home_gib: z.number().int().positive(),
  firewall: firewallPolicySchema,
  presets: z.array(presetRefSchema).optional(),
  /** Asked of a disposable from an image. A template version sets its own. */
  admin: z.enum(ADMIN_ACCESS_VALUES).optional(),
})

/** A saved way to start a disposable computer, which starts a fresh one each time. */
export type LaunchShortcut = z.infer<typeof shortcutSchema>

export const SHORTCUT = "Shortcut"
export const NO_SHORTCUT = "None"
export const SAVE_SHORTCUT = "Save as shortcut"
export const SHORTCUT_NAME = "Shortcut name"
export const SHORTCUT_HINT = "Kept in this browser. It saves the source, view, lifetime, size, network and administrator access, never a command."
export const SHORTCUT_NAME_PROBLEM = `Enter a name of 1 to ${MAX_SHORTCUT_NAME} characters.`
export const REMOVE_SHORTCUT = "Remove shortcut"
export const SHORTCUT_FRESH = "Each start makes a fresh computer."
export const SHORTCUT_GONE = "The machine or source changed. Choose an available source before starting."
export const SHORTCUT_NOT_KEPT = "This browser could not keep the shortcut."

export function shortcutSaved(name: string): string {
  return `Saved the shortcut ${name}.`
}

/** The shortcuts this browser keeps, leaving out any it can no longer read. */
export function readShortcuts(storage: Pick<TokenStorage, "getItem">): LaunchShortcut[] {
  try {
    const kept: unknown = JSON.parse(storage.getItem(SHORTCUTS_KEY) ?? "[]")
    return Array.isArray(kept) ? kept.flatMap((entry) => {
      const parsed = shortcutSchema.safeParse(entry)
      return parsed.success ? [parsed.data] : []
    }) : []
  } catch {
    return []
  }
}

function write(storage: Pick<TokenStorage, "setItem">, shortcuts: LaunchShortcut[]): LaunchShortcut[] {
  storage.setItem(SHORTCUTS_KEY, JSON.stringify(shortcuts))
  return shortcuts
}

/** Keeps `shortcut` first, in place of one of the same name, and at most `MAX_SHORTCUTS` in all. Only the fields a
 * shortcut holds are kept. */
export function keepShortcut(storage: Pick<TokenStorage, "getItem" | "setItem">, shortcut: LaunchShortcut): LaunchShortcut[] {
  const kept = shortcutSchema.parse(shortcut)
  return write(storage, [kept, ...readShortcuts(storage).filter((other) => other.name !== kept.name)].slice(0, MAX_SHORTCUTS))
}

export function dropShortcut(storage: Pick<TokenStorage, "getItem" | "setItem">, name: string): LaunchShortcut[] {
  return write(storage, readShortcuts(storage).filter((kept) => kept.name !== name))
}
