import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import type { workbenchClient } from "../client"
import { errorMessage } from "../model"
import type { GitRefs, Stash } from "../schema"
import type { Batch, Workbench } from "../use-workbench"
import type { Sync } from "./model"

type Client = ReturnType<typeof workbenchClient>
type CommandOutput = { stdout: string; stderr: string; truncated: boolean }
export type GitOutput = { title: string; text: string; failed: boolean }

/** Runs one Git operation at a time for the panel. `running` names the one
 * running. A failure shows in `output`, a success as a toast that can open
 * the command's output. Each run then catches the panel up and moves
 * `generation`, which tells the views that read Git to read again. */
export function useGitRunner(settle: Workbench["settle"]) {
  const [running, setRunning] = useState<string | null>(null)
  const [output, setOutput] = useState<GitOutput | null>(null)
  const [generation, setGeneration] = useState(0)
  const lock = useRef(false)
  const run = useCallback(async (label: string, task: () => Promise<CommandOutput | void>, changed?: ReadonlySet<string>) => {
    if (lock.current) return false
    lock.current = true
    setRunning(label)
    setOutput(null)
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
      setGeneration(previous => previous + 1)
      setRunning(null)
      lock.current = false
    }
  }, [settle])
  return { running, output, setOutput, generation, run }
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

/** Whether `batch` says the repository's own state may have moved. */
export const gitMoved = (batch: Batch) => batch.git || batch.all

/** The branches, tags and upstream, read again whenever the watch says the
 * repository moved or the panel ran an operation. */
export function useRefs(client: Client, batch: Batch, generation: number) {
  const [refs, setRefs] = useState<GitRefs | null>(null)
  const [moved, setMoved] = useState(batch.sequence)
  if (moved !== batch.sequence && gitMoved(batch)) setMoved(batch.sequence)
  useEffect(() => {
    let disposed = false
    client.refs().then(next => { if (!disposed) setRefs(next) }, () => undefined)
    return () => { disposed = true }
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
