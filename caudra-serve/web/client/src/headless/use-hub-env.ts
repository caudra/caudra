import { useCallback, useEffect, useState } from "react"

import type { EntryChange, HubEntry, HubEnvReply, HubName, NewEntry } from "@/env/api"
import { changedEntry, createdEntry, deletedEntry, hubEntryWords, STALE_HUB_ENV } from "@/env/text"
import type { HubSide, Sibling } from "@/headless/use-hub-assignments"
import { envRefusal, refusedStale, type EnvOutcome } from "@/headless/use-node-env"
import { useApp } from "@/store"

/** The hub's entries by variable name, names and each name's entries in order. */
export function entryGroups(reply: HubEnvReply): HubName[] {
  return reply.names
    .map((group) => ({ ...group, entries: [...group.entries].sort((left, right) => left.label.localeCompare(right.label)) }))
    .sort((left, right) => left.name.localeCompare(right.name))
}

/** The entry this hub's own shell commands use for `group`'s name, if any. */
export const inUse = (group: HubName | undefined) => group?.entries.find((entry) => entry.used_on_hub)

/** The other entries of `entry`'s name, which a node holding one of them switches from. */
export const siblingsOf = (group: HubName, entry: HubEntry): Sibling[] =>
  group.entries.filter((other) => other.id !== entry.id).map((other) => ({ id: other.id, label: other.label }))

/** Whether a new entry of `name` should start used on this hub: only while the hub uses none of that name. */
export const usesByDefault = (reply: HubEnvReply | null, name: string) => inUse(reply?.names.find((group) => group.name === name)) === undefined

/** The entries the hub lends, read again after each change, which `onChanged` hears. Values pass through to the hub and are kept nowhere. */
export function useHubEnv(onChanged?: () => void) {
  const client = useApp((state) => state.envClient)
  const [reply, setReply] = useState<HubEnvReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const read = await client.hub(signal)
      if (signal?.aborted) return
      setReply(read)
    } catch (error) {
      if (!signal?.aborted) setFailure(envRefusal(error, STALE_HUB_ENV))
    }
  }, [client])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal)
    return () => cancel.abort()
  }, [load])

  const reload = useCallback(() => load(), [load])
  const changed = async () => {
    await load()
    onChanged?.()
  }

  /** Runs one change against the revision read and reads again whatever it answered. */
  const run = async (change: (revision: string) => Promise<unknown>, said: string): Promise<EnvOutcome> => {
    if (reply === null) return { done: false, message: STALE_HUB_ENV, foreign: false }
    setFailure(null)
    setNotice(null)
    try {
      await change(reply.revision)
      setNotice(said)
      return { done: true }
    } catch (error) {
      const message = envRefusal(error, STALE_HUB_ENV)
      if (refusedStale(error)) setFailure(message)
      return { done: false, message, foreign: false }
    } finally {
      await changed()
    }
  }

  /** This hub's row of Manage nodes for `entry`: whether its own shell commands use it, one entry per name. Turning
   * it on makes it the hub's choice for the name, and turning the current one off leaves the name unused. */
  const hubSide = (group: HubName, entry: HubEntry): HubSide & ReturnType<typeof hubEntryWords> => {
    const current = inUse(group)
    const revision = reply?.revision
    return {
      on: entry.used_on_hub,
      changeable: revision !== undefined,
      ...hubEntryWords(entry.label, current === undefined || current.id === entry.id ? null : current.label),
      set: async (on) => {
        if (revision === undefined) return { outcome: "stale" }
        try {
          await client.useOnHub(revision, entry.name, on ? entry.id : null)
          return { outcome: "done" }
        } catch (error) {
          return refusedStale(error) ? { outcome: "stale" } : { outcome: "refused", reason: envRefusal(error, STALE_HUB_ENV) }
        } finally {
          await changed()
        }
      },
      reread: reload,
    }
  }

  return {
    reply,
    failure,
    notice,
    reload,
    hubSide,
    create: (entry: NewEntry) => run((at) => client.createEntry(at, entry), createdEntry(entry.label)),
    change: (entry: HubEntry, change: EntryChange) => run((at) => client.changeEntry(at, entry.id, change), changedEntry(change.label ?? entry.label)),
    remove: async (entry: HubEntry) => {
      const outcome = await run((at) => client.removeEntry(at, entry.id), deletedEntry(entry.label))
      if (!outcome.done) setFailure(outcome.message)
    },
    /** A literal variable entry's value, or null after saying why the hub showed none. */
    reveal: async (entry: HubEntry): Promise<string | null> => {
      try {
        return await client.revealEntry(entry.id)
      } catch (error) {
        setFailure(envRefusal(error, STALE_HUB_ENV))
        return null
      }
    },
  }
}

export type HubEnv = ReturnType<typeof useHubEnv>
