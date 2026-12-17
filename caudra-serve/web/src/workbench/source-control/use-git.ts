import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react"
import { toast } from "sonner"

import type { workbenchClient } from "@/workbench/client"
import type { HostedWorkbench } from "../editors"
import { errorMessage } from "@/lib/error-message"
import type { GitRefs, Stash } from "@/workbench/schema"
import type { Batch } from "../use-workbench"
import { keyOf } from "../use-worktree"
import type { Sync } from "./model"

/** How many more commits Fetch More brings in behind a shallow clone's edge. */
export const FETCH_MORE_COMMITS = 100

type Client = ReturnType<typeof workbenchClient>
type CommandOutput = { stdout: string; stderr: string; truncated: boolean }
export type GitOutput = { title: string; text: string; failed: boolean }

type GitState = { running: string | null; output: GitOutput | null; generation: number }

/** A worktree's Git operations, which every view of the worktree shares, so
 * the Source Control panel and the graph tab never run two at once. */
class GitQueue {
  state: GitState = { running: null, output: null, generation: 0 }
  private readonly listeners = new Set<() => void>()
  private readonly key: string

  constructor(key: string) {
    this.key = key
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    if (!queues.has(this.key)) queues.set(this.key, this)
    return () => { this.listeners.delete(listener); this.release() }
  }

  snapshot = () => this.state

  set(change: Partial<GitState>) {
    this.state = { ...this.state, ...change }
    for (const listener of this.listeners) listener()
  }

  release() {
    if (this.listeners.size === 0 && this.state.running === null && queues.get(this.key) === this) queues.delete(this.key)
  }
}

const queues = new Map<string, GitQueue>()

function queueOf(key: string) {
  let queue = queues.get(key)
  if (!queue) queues.set(key, queue = new GitQueue(key))
  return queue
}

/** Runs one Git operation at a time in the worktree, whichever view starts
 * it. `running` names the one running. A failure shows in `output`, a
 * success as a toast that can open the command's output. Each run then
 * catches the view up and moves `generation`, which tells the views that
 * read Git to read again. */
export function useGitRunner({ worktree, workbench: { settle } }: HostedWorkbench) {
  const queue = queueOf(keyOf(worktree))
  const { running, output, generation } = useSyncExternalStore(queue.subscribe, queue.snapshot)
  const setOutput = useCallback((next: GitOutput | null) => queue.set({ output: next }), [queue])
  const run = useCallback(async (label: string, task: () => Promise<CommandOutput | void>, changed?: ReadonlySet<string>) => {
    if (queue.state.running !== null) return false
    queue.set({ running: label, output: null })
    try {
      const result = await task()
      if (result) {
        const text = [result.stdout, result.stderr, result.truncated ? "Output truncated." : ""].filter(Boolean).join("\n")
        toast.success(`${label} completed`, text ? { action: { label: "Show Output", onClick: () => setOutput({ title: `${label} output`, text, failed: false }) } } : undefined)
      }
      return true
    } catch (error) {
      setOutput({ title: `${label} failed`, text: errorMessage(error), failed: true })
      return false
    } finally {
      await settle(changed)
      queue.set({ running: null, generation: queue.state.generation + 1 })
      queue.release()
    }
  }, [queue, settle, setOutput])
  return useMemo(() => ({ running, output, setOutput, generation, run }), [running, output, setOutput, generation, run])
}

export type GitRunner = ReturnType<typeof useGitRunner>

/** The commands' output one after another, as one command's. */
export function joined(...outputs: CommandOutput[]): CommandOutput {
  return {
    stdout: outputs.map(output => output.stdout).filter(Boolean).join("\n"),
    stderr: outputs.map(output => output.stderr).filter(Boolean).join("\n"),
    truncated: outputs.some(output => output.truncated),
  }
}

/** Fetch, pull, push and the sync button's action, for the branch `sync`
 * describes. Pull only fast-forwards, so a sync of a branch that has diverged
 * rebases its unpushed commits onto the upstream's. */
export function remoteActions(client: Client, run: GitRunner["run"], sync: Sync) {
  const publish = () => run("Publish Branch", () => client.push({ set_upstream: true }))
  return {
    fetch: () => run("Fetch", () => client.fetchRemote()),
    fetchMore: () => run("Fetch More", () => client.fetchRemote({ deepen: FETCH_MORE_COMMITS })),
    fetchAll: () => run("Fetch All", () => client.fetchRemote({ unshallow: true })),
    fetchRemotes: () => run("Fetch All Remotes", () => client.fetchRemote({ all: true })),
    fetchRemote: (remote: string) => run(`Fetch ${remote}`, () => client.fetchRemote({ remote })),
    pull: (rebase = false) => run(rebase ? "Pull (Rebase)" : "Pull", () => client.pull({ rebase })),
    push: (force = false) => sync.kind === "publish" ? publish() : run(force ? "Force Push" : "Push", () => client.push({ force })),
    sync: () => sync.kind === "publish" ? publish()
      : sync.kind === "sync" ? run("Synchronize Changes", async () => {
        const pulled = sync.behind ? [await client.pull({ rebase: sync.ahead > 0 })] : []
        return joined(...pulled, ...sync.ahead ? [await client.push()] : [])
      })
      : run("Fetch", () => client.fetchRemote()),
  }
}

export type RemoteActions = ReturnType<typeof remoteActions>

/** The branches, tags and upstream, read again whenever the watch says the
 * repository moved or the panel ran an operation. A view shown again reads
 * nothing unless one of those happened meanwhile. */
export function useRefs(client: Client, batch: Batch, generation: number) {
  const [refs, setRefs] = useState<GitRefs | null>(null)
  const read = useRef<{ client: Client; moved: number; generation: number } | null>(null)
  const { moved } = batch
  useEffect(() => {
    const last = read.current
    if (last?.client === client && last.moved === moved && last.generation === generation) return
    read.current = { client, moved, generation }
    let disposed = false
    let done = false
    client.refs().then(next => { done = true; if (!disposed) setRefs(next) }, () => { read.current = null })
    return () => {
      disposed = true
      if (!done) read.current = null
    }
  }, [client, moved, generation])
  return refs
}

export function useStashes(client: Client, load: boolean, generation: number) {
  const [stashes, setStashes] = useState<Stash[] | null>(null)
  useEffect(() => {
    if (!load) return
    let disposed = false
    client.stashes().then(next => { if (!disposed) setStashes(next.stashes) }, () => { if (!disposed) setStashes([]) })
    return () => { disposed = true }
  }, [client, load, generation])
  return stashes
}
