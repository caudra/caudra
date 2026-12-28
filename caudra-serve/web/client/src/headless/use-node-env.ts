import { useCallback, useEffect, useState } from "react"

import { ENV_READ_OPERATION, ENV_REVEAL_OPERATION, ENV_WRITE_OPERATION, type EnvOp, type EnvReply, type HostRow, type SecretScope } from "@/env/api"
import { deletedSecret, deletedVariable, forwardedName, movedSecret, patternAdded, patternRemoved, renewedSecret, savedSecret, savedVariable, STALE_ENV } from "@/env/text"
import { Refused } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

const STALE_STATUS = 412
const FOREIGN_ENTRY_KIND = "foreign_entry"

/** A node's environment as the page shows it: not read yet, not served by the node, unreadable, or read, with what
 * the node lets this page do with it. */
export type EnvView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; reply: EnvReply; canWrite: boolean; canReveal: boolean }

/** How a change from a dialog ended: done, or refused with why and whether the node asks to replace a variable of the
 * same name. */
export type EnvOutcome = { done: true } | { done: false; message: string; foreign: boolean }

export const refusedStale = (error: unknown) => error instanceof Refused && error.status === STALE_STATUS
const kindOf = (error: unknown) => (error instanceof Refused ? (error.details as { kind?: unknown } | undefined)?.kind : undefined)

/** What the user reads of a refusal: the stale words for a 412, each problem a refused edit named, or its message. */
export function envRefusal(error: unknown, stale: string): string {
  if (refusedStale(error)) return stale
  const problems = error instanceof Refused ? (error.details as { errors?: unknown } | undefined)?.errors : undefined
  if (Array.isArray(problems)) {
    const said = problems.map((problem: { message?: unknown }) => problem.message).filter((message): message is string => typeof message === "string")
    if (said.length > 0) return said.join(" ")
  }
  return error instanceof Error ? error.message : String(error)
}

/** The ops that save `value` under `name`, replacing the variable it was saved under as `previous`. */
export function setOps(name: string, value: string, previous?: string): EnvOp[] {
  return [...(previous !== undefined && previous !== name ? [{ op: "unset", name: previous } as const] : []), { op: "set", name, value }]
}

export type HostGroup = "forwarded" | "not_forwarded" | "unforwardable"

/** Which group a host variable shows in: forwarded by any means, forwardable but not forwarded, or never forwardable. */
export function hostGroup(row: HostRow): HostGroup {
  if (row.forwarding.state === "not_forwarded") return "not_forwarded"
  return row.forwarding.state === "unforwardable" ? "unforwardable" : "forwarded"
}

/** Whether the user may turn forwarding of `row` on or off: only one `pass` lists by name or none forwards yet. */
export const switchable = (row: HostRow) => row.forwarding.state === "listed" || row.forwarding.state === "not_forwarded"

/** The host variables whose name holds `query`, case aside, by group in the order the page shows them. */
export function hostGroups(rows: readonly HostRow[], query: string): [HostGroup, HostRow[]][] {
  const needle = query.trim().toLowerCase()
  const shown = rows.filter((row) => row.name.toLowerCase().includes(needle))
  return (["forwarded", "not_forwarded", "unforwardable"] as const).map((group) => [group, shown.filter((row) => hostGroup(row) === group)])
}

/** The variables and secrets of `node`. Every change goes against the revision the page read, and the page reads them
 * again after it, so it never shows what it guessed. Secret values pass through and are kept nowhere. `onChanged` runs
 * after each change, for a page that shows more of what it touched. */
export function useNodeEnv(node: NodeId, onChanged?: () => void) {
  const client = useApp((state) => state.envClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<EnvView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [generation, setGeneration] = useState(0)

  const load = useCallback(async (signal?: AbortSignal): Promise<EnvView> => {
    try {
      const operations = await capabilities.operations(node, signal)
      if (!operations.includes(ENV_READ_OPERATION)) return { state: "unsupported" }
      const reply = await client.read(node, signal)
      return { state: "ready", reply, canWrite: operations.includes(ENV_WRITE_OPERATION), canReveal: operations.includes(ENV_REVEAL_OPERATION) }
    } catch (error) {
      return { state: "failed", message: envRefusal(error, STALE_ENV) }
    }
  }, [capabilities, client, node])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal).then((read) => { if (!cancel.signal.aborted) setView(read) })
    return () => cancel.abort()
  }, [load, generation])

  const reread = useCallback(() => setGeneration((current) => current + 1), [])
  const revision = view.state === "ready" ? view.reply.revision : null

  /** Runs one change against the revision read, says `said` once it lands, then reads again whatever it answered. Until
   * that is read, the next change goes against the revision that this one answered. A stale revision says so on the page
   * as well. */
  const run = async (change: (revision: string) => Promise<string>, said: string): Promise<EnvOutcome> => {
    if (revision === null) return { done: false, message: STALE_ENV, foreign: false }
    setBusy(true)
    setFailure(null)
    setNotice(null)
    try {
      const next = await change(revision)
      setView((shown) => (shown.state === "ready" ? { ...shown, reply: { ...shown.reply, revision: next } } : shown))
      setNotice(said)
      return { done: true }
    } catch (error) {
      const message = envRefusal(error, STALE_ENV)
      if (refusedStale(error)) setFailure(message)
      return { done: false, message, foreign: kindOf(error) === FOREIGN_ENTRY_KIND }
    } finally {
      setBusy(false)
      reread()
      onChanged?.()
    }
  }
  /** Runs a change no dialog waits on, saying a refusal on the page. */
  const act = async (change: (revision: string) => Promise<string>, said: string) => {
    const outcome = await run(change, said)
    if (!outcome.done) setFailure(outcome.message)
  }

  const edit = (ops: EnvOp[], said: string) => run((at) => client.edit(node, at, ops), said)

  return {
    view,
    revision,
    canWrite: view.state === "ready" && view.canWrite,
    canReveal: view.state === "ready" && view.canReveal,
    notice,
    failure,
    busy,
    reread,
    saveVariable: (name: string, value: string, previous?: string) => edit(setOps(name, value, previous), savedVariable(name)),
    deleteVariable: (name: string) => act((at) => client.edit(node, at, [{ op: "unset", name }]), deletedVariable(name)),
    forward: (name: string, on: boolean) => act((at) => client.edit(node, at, [{ op: on ? "forward" : "unforward", name }]), forwardedName(name, on)),
    addPattern: (pattern: string) => edit([{ op: "pass_add", pattern }], patternAdded(pattern)),
    removePattern: (pattern: string) => act((at) => client.edit(node, at, [{ op: "pass_remove", pattern }]), patternRemoved(pattern)),
    /** A literal variable's value, or null after saying why the node showed none. */
    reveal: async (name: string): Promise<string | null> => {
      try {
        return await client.reveal(node, name)
      } catch (error) {
        setFailure(envRefusal(error, STALE_ENV))
        return null
      }
    },
    saveSecret: (name: string, value: string, scope: SecretScope, replace: boolean) => run((at) => client.saveSecret(node, at, name, value, scope, replace), savedSecret(name)),
    deleteSecret: (name: string, scope: SecretScope) => act((at) => client.deleteSecret(node, at, name, scope), deletedSecret(name)),
    /** Lets every session use the secret, or those of `space` where the sessions are divided. */
    moveSecret: (name: string, session: string, replace: boolean, space: string | null) => run((at) => client.moveSecret(node, at, name, session, replace), movedSecret(name, space)),
    renewSecret: (name: string, session: string) => act(() => client.renewSecret(node, name, session), renewedSecret(name)),
  }
}

export type NodeEnv = ReturnType<typeof useNodeEnv>
