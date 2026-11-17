import { useContext, useEffect, useState, type FormEvent } from "react"
import { useShallow } from "zustand/react/shallow"

import type { ChatPlacement } from "@/center/model"
import { Button } from "@/components/ui/button"
import { DialogBody, DialogFooter, DialogForm } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { newTerminalDirectory, newTerminalNode } from "@/lib/session-directory"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { PROCESS_KINDS, THIS_MACHINE } from "@/nodes/nodes-panel"
import { instancePolicy, soleInstance } from "@/nodes/routing"
import { checkoutAt, projectsApi, type Worktree } from "@/projects/api"
import { modelsOf, newSessionRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { DEVICE_TOKEN } from "@/store/shell"

const NEW_WORKTREE = "__new__"
/** Marks a root a node may start sessions in among the projects it lists. */
const ROOT = "root:"
const MODEL_KEY = "caudra.new-session-model"
const SELECT = "h-11 w-full min-w-0 rounded-md border bg-background px-3 text-base sm:text-sm"

/** Starts a session, its chat shown as `placement` says, in a new tab
 * unless given, offering `place` first when given. */
export default function NewSession({
  complete,
  onBusyChange,
  placement,
  place,
  dialog = false,
}: {
  complete?: (id: string) => void
  onBusyChange?: (busy: boolean) => void
  placement?: ChatPlacement
  place?: { node?: NodeId; instance?: string; cwd?: string }
  /** Lays the form out as a dialog's scrolling body and pinned footer. */
  dialog?: boolean
}) {
  const store = useContext(StoreContext)!
  const remotes = useApp(useShallow(remoteMachines))
  const [node, setNode] = useState<NodeId>(() => {
    const initial = place?.node ?? newTerminalNode(store.getState())
    const remote = remotes.find((machine) => machine.id === initial)
    return remote !== undefined && newSessionRefusal(remote) === null ? initial : SELF_NODE
  })
  const machine = remotes.find((remote) => remote.id === node)
  const [instance, setInstance] = useState(() =>
    place?.instance !== undefined && place.node === node ? place.instance : soleInstance(machine)?.instance
  )
  const needsInstance = machine !== undefined && machine.instances.length > 1 && instance === undefined
  const refusal = machine === undefined ? null : newSessionRefusal(machine, instance)
  const listedProjects = useApp((state) => projectsOf(state, node))
  const projects = listedProjects?.filter((project) => !needsInstance && (instance === undefined || project.instance === instance))
  const roots = (instancePolicy(machine, instance)?.roots ?? []).filter((root) => !projects?.some((project) => project.root === root))
  const directory = useApp((state) =>
    place?.cwd !== undefined ? ((place.node ?? SELF_NODE) === node ? place.cwd : null) : newTerminalNode(state) === node ? newTerminalDirectory(state) : null
  )
  const catalog = useApp((state) => modelsOf(state, node, instance))
  const refreshModels = useApp((state) => state.refreshModels)
  const at = directory === null ? undefined : checkoutAt(directory, projects ?? [])
  const initial = at?.project ?? projects?.[0]
  /** The project and worktree the user chose, else those `directory` names
   * once the projects are listed. */
  const [picked, setPicked] = useState<{ project: string; worktree: string } | null>(null)
  const projectId = picked?.project ?? initial?.id ?? ""
  const project = projects?.find((project) => project.id === projectId)
  const root = projectId.startsWith(ROOT) ? projectId.slice(ROOT.length) : null
  const worktreeId = picked?.worktree ?? (at?.worktree ?? initial?.worktrees?.find((tree) => tree.main))?.id ?? ""
  const worktree = project?.worktrees?.find((tree) => tree.id === worktreeId)
  const [branch, setBranch] = useState("")
  const [base, setBase] = useState("")
  const [branches, setBranches] = useState<string[]>([])
  const [model, setModel] = useState(() => localStorage.getItem(MODEL_KEY) ?? "")
  const chosen = catalog?.models.some((row) => row.id === model) ? model : (catalog?.defaultModel ?? "")
  const [openedAdvanced, setAdvanced] = useState<boolean | null>(null)
  const advanced = openedAdvanced ?? !initial
  const [cwd, setCwd] = useState(directory ?? "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [created, setCreated] = useState<Worktree | null>(null)
  useEffect(() => {
    void refreshModels()
  }, [refreshModels])
  useEffect(() => {
    if (node !== SELF_NODE && instance !== undefined) void refreshModels(node, instance)
  }, [node, instance, refreshModels])
  useEffect(() => {
    let disposed = false
    setBranches([])
    const main = project?.worktrees?.find((tree) => tree.main)
    if (main)
      void workbenchClient(main.id, { node: main.node, instance: main.instance, token: () => localStorage.getItem(DEVICE_TOKEN) })
        .refs()
        .then((result) => {
          if (!disposed) setBranches(result.branches.map((branch) => branch.name))
        })
        .catch(() => undefined)
    return () => {
      disposed = true
    }
  }, [project?.id, project?.instance])
  const chooseProject = (id: string) => {
    setPicked({ project: id, worktree: projects?.find((row) => row.id === id)?.worktrees?.find((tree) => tree.main)?.id ?? "" })
    setCreated(null)
  }
  const chooseNode = (chosen: NodeId, selected = soleInstance(remotes.find((remote) => remote.id === chosen))?.instance) => {
    const listed = projectsOf(store.getState(), chosen)?.filter((project) => selected === undefined || project.instance === selected)
    const shared = instancePolicy(remotes.find((remote) => remote.id === chosen), selected)?.roots ?? []
    const first = listed?.[0]?.id ?? (shared[0] === undefined ? "" : `${ROOT}${shared[0]}`)
    setNode(chosen)
    setInstance(selected)
    setPicked({ project: first, worktree: listed?.[0]?.worktrees?.find((tree) => tree.main)?.id ?? "" })
    setCreated(null)
    setAdvanced(first === "")
    setCwd("")
  }
  const submit = async () => {
    if (busy) return
    setBusy(true)
    onBusyChange?.(true)
    setError(null)
    try {
      let target = advanced ? cwd.trim() : (root ?? worktree?.root ?? project?.root ?? "")
      if (!advanced && worktreeId === NEW_WORKTREE && project) {
        const tree =
          created ??
          (await projectsApi(fetch, localStorage, nodeOf(project), instance).createWorktree(
            project.id,
            branch.trim(),
            base || undefined
          ))
        setCreated(tree)
        target = tree.root
        void store.getState().refreshProjectsFor(tree.root, nodeOf(project))
      }
      if (!target) throw new Error("Choose a project or enter its directory")
      const previous = store.getState().activeSessionId
      await store.getState().newSession(target, chosen || undefined, node, instance, placement)
      const state = store.getState()
      if (state.chatError || !state.activeSessionId || state.activeSessionId === previous)
        throw new Error(state.chatError ?? "Could not start the session")
      if (model) localStorage.setItem(MODEL_KEY, model)
      complete?.(state.activeSessionId)
    } catch (error) {
      setError(error instanceof Error ? error.message : "Could not start the session")
    } finally {
      setBusy(false)
      onBusyChange?.(false)
    }
  }
  const onSubmit = (event: FormEvent) => {
    event.preventDefault()
    void submit()
  }
  const fields = (
    <>
      <fieldset disabled={busy} className="grid min-w-0 gap-4">
        {remotes.length > 0 && (
          <label className="grid min-w-0 gap-1.5 text-sm">
            Machine
            <select
              aria-label="Machine"
              className={SELECT}
              value={node}
              onChange={(event) => chooseNode(event.target.value as NodeId)}
            >
              <option value={SELF_NODE}>{THIS_MACHINE}</option>
              {remotes.map((remote) => {
                const why = newSessionRefusal(remote)
                return (
                  <option key={remote.id} value={remote.id} disabled={why !== null}>
                    {why === null ? remote.label : `${remote.label} · ${why}`}
                  </option>
                )
              })}
            </select>
          </label>
        )}
        {machine && machine.instances.length > 1 && (
          <label className="grid min-w-0 gap-1.5 text-sm">
            Instance
            <select aria-label="Instance" className={SELECT} value={instance ?? ""} onChange={(event) => chooseNode(node, event.target.value || undefined)}>
              <option value="">Choose an instance</option>
              {machine.instances.map((row) => (
                <option key={row.instance} value={row.instance} disabled={newSessionRefusal(machine, row.instance) !== null}>
                  {PROCESS_KINDS[row.process_kind]} · PID {row.pid}
                </option>
              ))}
            </select>
          </label>
        )}
        <label className="grid min-w-0 gap-1.5 text-sm">
          Project
          <select
            aria-label="Project"
            className={SELECT}
            value={projectId}
            onChange={(event) => {
              chooseProject(event.target.value)
              setAdvanced(false)
            }}
          >
            <option value="">Choose a project</option>
            {projects?.map((project) => (
              <option key={project.id} value={project.id}>
                {project.name}
              </option>
            ))}
            {roots.map((root) => (
              <option key={root} value={`${ROOT}${root}`}>
                {root}
              </option>
            ))}
          </select>
        </label>
        {project?.worktrees && !advanced && (
          <label className="grid min-w-0 gap-1.5 text-sm">
            Worktree
            <select
              aria-label="Worktree"
              className={SELECT}
              value={worktreeId}
              onChange={(event) => {
                setPicked({ project: projectId, worktree: event.target.value })
                setCreated(null)
              }}
            >
              {project.worktrees.map((tree) => (
                <option key={tree.id} value={tree.id}>
                  {tree.branch ?? "Detached HEAD"}
                  {tree.main ? " (main checkout)" : ""}
                </option>
              ))}
              <option value={NEW_WORKTREE}>Create a new worktree</option>
            </select>
          </label>
        )}
        {!advanced && worktreeId === NEW_WORKTREE ? (
          <div className="grid gap-3 sm:grid-cols-2">
            <label className="grid gap-1.5 text-sm">
              New branch
              <Input
                aria-label="New branch"
                value={branch}
                onChange={(event) => {
                  setBranch(event.target.value)
                  setCreated(null)
                }}
                placeholder="Generated if left empty"
                autoCapitalize="none"
              />
            </label>
            <label className="grid gap-1.5 text-sm">
              Start from
              <select
                aria-label="Base branch"
                className={SELECT}
                value={base}
                onChange={(event) => {
                  setBase(event.target.value)
                  setCreated(null)
                }}
              >
                <option value="">Current HEAD</option>
                {branches.map((branch) => (
                  <option key={branch}>{branch}</option>
                ))}
              </select>
            </label>
          </div>
        ) : (
          worktree &&
          !advanced && (
            <p className="break-all text-xs text-muted-foreground">
              Branch {worktree.branch ?? "detached HEAD"} · {worktree.root}
            </p>
          )
        )}
        <label className="grid min-w-0 gap-1.5 text-sm">
          Model
          <select
            aria-label="Model for new session"
            className={SELECT}
            value={chosen}
            onChange={(event) => setModel(event.target.value)}
          >
            {!catalog && <option value="">Server default</option>}
            {catalog?.models.map((model) => (
              <option key={model.id} value={model.id}>
                {model.name} · {model.provider}
              </option>
            ))}
          </select>
        </label>
        <details
          open={advanced}
          onToggle={(event) => {
            if (event.currentTarget.open !== advanced) setAdvanced(event.currentTarget.open)
          }}
        >
          <summary className="py-2 text-sm">Advanced directory</summary>
          <label className="grid gap-1.5 text-xs text-muted-foreground">
            {machine === undefined
              ? "An absolute directory on the server"
              : `An absolute directory on ${machine.label}, inside a root it shares`}
            <Input
              aria-label="Project directory"
              data-testid="cwd"
              value={cwd}
              onChange={(event) => setCwd(event.target.value)}
              placeholder="/path/to/project"
              autoCapitalize="none"
              autoCorrect="off" autoComplete="off"
              spellCheck={false}
            />
          </label>
        </details>
      </fieldset>
      {created && (
        <p className="break-all text-xs text-muted-foreground">
          Created worktree {created.root}. It stays available if starting the session fails.
        </p>
      )}
      {refusal !== null && (
        <p role="alert" className="text-sm text-destructive" data-testid="machine-refusal">
          {refusal}
        </p>
      )}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </>
  )
  const start = (
    <Button
      type="submit"
      disabled={busy || refusal !== null || needsInstance || (advanced ? !cwd.trim() : !project && root === null)}
      data-testid="new-session"
    >
      {busy ? "Starting…" : "New session"}
    </Button>
  )
  return dialog ? (
    <DialogForm data-testid="new-session-flow" onSubmit={onSubmit}>
      <DialogBody className="flex flex-col gap-4">{fields}</DialogBody>
      <DialogFooter>{start}</DialogFooter>
    </DialogForm>
  ) : (
    <form data-testid="new-session-flow" className="flex min-h-0 flex-col gap-4" onSubmit={onSubmit}>
      {fields}
      {start}
    </form>
  )
}
