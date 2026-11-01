import { useContext, useEffect, useState } from "react"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { newTerminalDirectory } from "@/lib/session-directory"
import { nodeOf } from "@/lib/node"
import { projectsApi, type Worktree } from "@/projects/api"
import { StoreContext, useApp } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { DEVICE_TOKEN } from "@/store/shell"

const NEW_WORKTREE = "__new__"
const MODEL_KEY = "caudra.new-session-model"
const SELECT = "h-11 w-full min-w-0 rounded-md border bg-background px-3 text-base sm:text-sm"

export default function NewSession({
  complete,
  onBusyChange,
}: {
  complete?: (id: string) => void
  onBusyChange?: (busy: boolean) => void
}) {
  const store = useContext(StoreContext)!
  const projects = useApp((state) => state.projectTree)
  const directory = useApp(newTerminalDirectory)
  const catalog = useApp((state) => state.modelCatalog)
  const refreshModels = useApp((state) => state.refreshModels)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const initial = projects?.find((project) => directory?.startsWith(project.root)) ?? projects?.[0]
  const [projectId, setProject] = useState(initial?.id ?? "")
  const project = projects?.find((project) => project.id === projectId)
  const [worktreeId, setWorktree] = useState(
    project?.worktrees?.find((tree) => tree.root === directory)?.id ??
      project?.worktrees?.find((tree) => tree.main)?.id ??
      ""
  )
  const worktree = project?.worktrees?.find((tree) => tree.id === worktreeId)
  const [branch, setBranch] = useState("")
  const [base, setBase] = useState("")
  const [branches, setBranches] = useState<string[]>([])
  const [model, setModel] = useState(() => localStorage.getItem(MODEL_KEY) ?? "")
  const chosen = catalog?.models.some((row) => row.id === model) ? model : (catalog?.defaultModel ?? "")
  const [advanced, setAdvanced] = useState(!initial)
  const [cwd, setCwd] = useState(directory ?? "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [created, setCreated] = useState<Worktree | null>(null)
  useEffect(() => {
    void refreshProjects()
    void refreshSessions().then(refreshModels)
  }, [refreshProjects, refreshSessions, refreshModels])
  useEffect(() => {
    let disposed = false
    setBranches([])
    const main = project?.worktrees?.find((tree) => tree.main)
    if (main)
      void workbenchClient(main.id, { node: main.node, token: () => localStorage.getItem(DEVICE_TOKEN) })
        .branches()
        .then((result) => {
          if (!disposed) setBranches(result.branches)
        })
        .catch(() => undefined)
    return () => {
      disposed = true
    }
  }, [project?.id])
  const chooseProject = (id: string) => {
    setProject(id)
    setWorktree(
      projects?.find((row) => row.id === id)?.worktrees?.find((tree) => tree.main)?.id ?? ""
    )
    setCreated(null)
  }
  const submit = async () => {
    if (busy) return
    setBusy(true)
    onBusyChange?.(true)
    setError(null)
    try {
      let target = advanced ? cwd.trim() : (worktree?.root ?? project?.root ?? "")
      if (!advanced && worktreeId === NEW_WORKTREE && project) {
        const tree =
          created ??
          (await projectsApi(fetch, localStorage, nodeOf(project)).createWorktree(
            project.id,
            branch.trim(),
            base || undefined
          ))
        setCreated(tree)
        target = tree.root
        void refreshProjects()
      }
      if (!target) throw new Error("Choose a project or enter its directory")
      const previous = store.getState().activeSessionId
      await store.getState().newSession(target, chosen || undefined)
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
  return (
    <form
      data-testid="new-session-flow"
      className="flex min-h-0 flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault()
        void submit()
      }}
    >
      <fieldset disabled={busy} className="grid min-w-0 gap-4">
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
                setWorktree(event.target.value)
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
        <details open={advanced} onToggle={(event) => setAdvanced(event.currentTarget.open)}>
          <summary className="cursor-pointer py-2 text-sm">Advanced directory</summary>
          <label className="grid gap-1.5 text-xs text-muted-foreground">
            An absolute directory on the server
            <Input
              aria-label="Project directory"
              data-testid="cwd"
              value={cwd}
              onChange={(event) => setCwd(event.target.value)}
              placeholder="/path/to/project"
              autoCapitalize="none"
              autoCorrect="off"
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
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      <Button
        type="submit"
        disabled={busy || (advanced ? !cwd.trim() : !project)}
        data-testid="new-session"
      >
        {busy ? "Starting…" : "New session"}
      </Button>
    </form>
  )
}
