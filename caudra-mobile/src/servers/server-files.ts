import { Directory, File, Paths } from "expo-file-system"

import type { StoredText } from "@/chat/outbox"

/** Where the app keeps each server's files, among its private files. `plugins/with-push-backup.js` keeps it out of backups. */
const SERVERS_DIRECTORY = "servers"
const OUTBOX_FILE = "outbox.json"
const SNAPSHOT_FILE = "snapshot.json"
const PREVIEWS = "chat-previews"
const PARTIAL_SUFFIX = ".partial"

const wiped = new Set<string>()

export function previewDirectory(serverId: string) {
  return new Directory(Paths.cache, PREVIEWS, serverId)
}

/** The files the app keeps for one server: its waiting prompts and the copy it shows offline. */
export interface ServerFiles {
  outbox: StoredText
  snapshot: StoredText
  /** Deletes them, and writes nothing more, for a server the app forgets, from this or any other handle. */
  wipe: () => void
}

export function serverFiles(serverId: string): ServerFiles {
  const directory = new Directory(Paths.document, SERVERS_DIRECTORY, serverId)

  function stored(name: string): StoredText {
    return {
      read: () => {
        const file = new File(directory, name)
        return file.exists ? file.textSync() : null
      },
      write: (text) => {
        if (wiped.has(serverId)) return
        directory.create({ intermediates: true, idempotent: true })
        const partial = new File(directory, `${name}${PARTIAL_SUFFIX}`)
        partial.writeSync(text)
        partial.moveSync(new File(directory, name), { overwrite: true })
      },
    }
  }

  return {
    outbox: stored(OUTBOX_FILE),
    snapshot: stored(SNAPSHOT_FILE),
    wipe: () => {
      wiped.add(serverId)
      remove(directory)
      remove(previewDirectory(serverId))
    },
  }
}

function remove(entry: Directory | File) {
  try {
    if (entry.exists) entry.delete()
  } catch (error) {
    console.warn("Caudra could not delete what it kept for a server", error)
  }
}

export function sweepPreviews() {
  remove(new Directory(Paths.cache, PREVIEWS))
}

/** Deletes the files of servers the app no longer knows, as a sign-out the app was closed during leaves. */
export function sweepServerFiles(knownIds: readonly string[]) {
  sweepPreviews()
  const root = new Directory(Paths.document, SERVERS_DIRECTORY)
  if (!root.exists) return
  for (const entry of root.list()) {
    if (!knownIds.includes(entry.name)) remove(entry)
  }
}
