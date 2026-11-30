import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"

import { worktreeKey, worktreeRef, type WorktreeRef } from "@/center/model"
import { nodeIdSchema } from "@/lib/node"
import type { AppState, TokenStorage } from "@/store"

export const RECENT_FILES_KEY = "caudra-recent-files"
export const MAX_RECENT_FILES = 50

const recentFileSchema = z.strictObject({
  node: nodeIdSchema,
  instance: z.string().optional(),
  worktree: z.string(),
  path: z.string(),
  at: z.number(),
})

/** A file this browser opened, in the worktree that holds it, and when. */
export type RecentFile = z.infer<typeof recentFileSchema>
/** A file in a worktree, as a tab names it. */
export type FileRef = WorktreeRef & { path: string }

function fileKey(file: FileRef): string {
  return `${worktreeKey(file)}/${file.path}`
}

/** `files` with `file` first, opened `at`, once, and no more than {@link MAX_RECENT_FILES}. */
export function withRecentFile(files: RecentFile[], file: FileRef, at: number): RecentFile[] {
  const key = fileKey(file)
  const entry = { ...worktreeRef(file), path: file.path, at }
  return [entry, ...files.filter((other) => fileKey(other) !== key)].slice(0, MAX_RECENT_FILES)
}

/** The files this browser kept, newest first, or none when what it kept does not parse. */
export function parseRecentFiles(stored: string | null): RecentFile[] {
  try {
    const parsed = z.array(recentFileSchema).safeParse(JSON.parse(stored ?? "[]"))
    return parsed.success ? parsed.data.slice(0, MAX_RECENT_FILES) : []
  } catch {
    return []
  }
}

export interface RecentFilesState {
  /** The files this browser opened, newest first. */
  recentFiles: RecentFile[]
  recordRecentFile: (file: FileRef) => void
  /** Forgets `file`, once a read found it gone. */
  forgetRecentFile: (file: FileRef) => void
}

export function createRecentFilesSlice(storage: TokenStorage, now: () => number = Date.now): StateCreator<AppState, [], [], RecentFilesState> {
  let stored: string | null = null
  try {
    stored = storage.getItem(RECENT_FILES_KEY)
  } catch {}
  return (set, get) => {
    const keep = (recentFiles: RecentFile[]) => {
      set({ recentFiles })
      try {
        storage.setItem(RECENT_FILES_KEY, JSON.stringify(recentFiles))
      } catch {}
    }
    return {
      recentFiles: parseRecentFiles(stored),
      recordRecentFile: (file) => keep(withRecentFile(get().recentFiles, file, now())),
      forgetRecentFile: (file) => {
        const key = fileKey(file)
        const files = get().recentFiles
        if (files.some((other) => fileKey(other) === key)) keep(files.filter((other) => fileKey(other) !== key))
      },
    }
  }
}
