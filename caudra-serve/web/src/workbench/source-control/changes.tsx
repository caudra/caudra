import { useState } from "react"
import { CheckIcon, CloudUploadIcon, GitBranchIcon, ListTodoIcon, RefreshCwIcon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "#web/components/ui/button"
import { RepoPullRequests } from "#web/integrations/change-requests/list"
import { Notice } from "#web/components/surfaces/notice"
import { useShell } from "#web/components/shell"
import { issueConnections } from "@/integrations/connection"
import { publishConnections } from "#web/integrations/repositories/model"
import { PublishForm, type Destination } from "#web/integrations/repositories/publish"
import { useIntegrations } from "#web/integrations/use-integrations"
import { useCompareBranches } from "../compare-selection"
import { WorkbenchDialog, type ActionDialog } from "../dialogs"
import type { HostedWorkbench } from "../editors"
import { dirty } from "@/workbench/model"
import { useOpenInTab } from "../open"
import type { GitRefs } from "@/workbench/schema"
import { worktreeRefOf } from "../use-worktree"
import { BranchPicker, type BranchChoice } from "./branch-picker"
import { ChangeList } from "./change-list"
import { CommitBox } from "./commit-box"
import { CHANGES_VIEW, useFileView } from "./file-view"
import { WorktreeActivity } from "./graph/session-marks"
import { commitBlocker, commitLabel, primaryCommit, syncState, type CommitMode } from "./model"
import { Action, GitOutputPanel, Section } from "./parts"
import { abortLabel, OperationBar } from "./operation-bar"
import { MoreMenu, SyncButton, type MenuCommand } from "./toolbar"
import { joined, remoteActions, type GitRunner } from "./use-git"

const MAX_PATHS = 1000
export const FIND_AN_ISSUE = "Find an issue"

type Operation = "stage" | "unstage" | "discard"

/** The branch, the commit box and the changed files in Merge Changes,
 * Staged Changes and Changes. A click opens a file's diff in the preview tab,
 * a double click keeps it open. */
export function ChangesSection({ hosted, git, refs, open, toggle, className }: { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs | null; open: boolean; toggle: () => void; className?: string }) {
  const { worktree, workbench, client } = hosted
  const status = workbench.status
  const openInTab = useOpenInTab()
  const compareBranches = useCompareBranches()
  const [message, setMessage] = useState("")
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [picking, setPicking] = useState(false)
  const [tree, setTree] = useFileView(CHANGES_VIEW)
  const sync = syncState(refs)
  const actions = remoteActions(client, git.run, sync)
  const branch = refs?.current ?? status?.branch ?? null
  const primary = primaryCommit(status)
  const operation = status?.operation ?? null
  const blocker = (mode: CommitMode) => commitBlocker(status, message, git.running, mode)
  const mutate = (label: string, operation: Operation, paths: string[]) => git.run(label, async () => {
    for (let offset = 0; offset < paths.length; offset += MAX_PATHS) await client[operation](paths.slice(offset, offset + MAX_PATHS))
  }, new Set(paths))
  const discard = (paths: string[], name: string) => setDialog({
    title: "Discard changes from disk?", description: `Discard changes to ${name}. Tracked files return to their staged contents. Untracked files are deleted. This cannot be undone.`, action: "Discard", destructive: true,
    run: async () => { await mutate("Discard", "discard", paths) },
  })
  const commit = async (mode: CommitMode) => {
    const committed = await git.run(commitLabel(mode), async () => {
      const result = await client.commit({ message, amend: !!mode.amend, all: !!mode.all })
      return mode.push ? joined(result, await client.push(sync.kind === "publish" ? { set_upstream: true } : {})) : result
    })
    if (committed) setMessage("")
  }
  const undo = () => setDialog({
    title: "Undo last commit?", description: "Git removes the last commit and returns its changes to Staged Changes. Its message returns to the commit box.", action: "Undo Commit",
    run: async () => {
      await git.run("Undo Last Commit", async () => {
        const result = await client.undoCommit()
        setMessage([result.commit.summary, result.commit.body].filter(Boolean).join("\n\n"))
        if (result.pushed) toast.warning("The undone commit was already pushed. Its remote branch still has it, so the next push must be a force push.")
        return result
      })
    },
  })
  const choose = (choice: BranchChoice) => {
    if (choice.kind === "switch") { void git.run(`Switch to ${choice.name}`, () => client.switchBranch(choice.name)); return }
    const create = (name: string) => git.run(`Create branch ${name}`, () => client.createBranch(name, choice.from)).then(() => undefined)
    if (choice.name) void create(choice.name)
    else setDialog({ title: "Create branch", description: `The new branch starts at ${choice.from ?? "the current commit"} and becomes the checked-out branch.`, action: "Create Branch", initial: "", label: "Branch name", run: create })
  }
  const drafts = Object.values(workbench.documents).some(dirty)
  const { openIssues } = useShell()
  const integrations = useIntegrations().data ?? null
  const [publishing, setPublishing] = useState<Destination | null>(null)
  const services: MenuCommand[] = [
    ...(integrations && issueConnections(integrations).length > 0 ? [{ label: FIND_AN_ISSUE, icon: ListTodoIcon, onSelect: openIssues }] : []),
    ...(status ? publishConnections(integrations, status.remote).map(destination => ({ label: `Publish to ${destination.descriptor.name}`, icon: CloudUploadIcon, title: destination.connection.host, onSelect: () => setPublishing(destination) })) : []),
  ]
  return <Section title="Changes" open={open} toggle={toggle} className={className} actions={<>
    <Action label={commitLabel(primary)} reason={blocker(primary)} onClick={() => { void commit(primary) }}><CheckIcon /></Action>
    <Action label="Refresh" disabled={!!git.running} onClick={() => { void git.run("Refresh", async () => { await workbench.refresh() }) }}><RefreshCwIcon /></Action>
    <MoreMenu client={client} git={git} sync={sync} actions={actions} remotes={refs?.remote_names ?? []} tree={tree} setTree={setTree} confirm={setDialog} openGraph={() => openInTab.graph(worktreeRefOf(worktree))} openBoard={() => openInTab.board(worktreeRefOf(worktree))}
      compareBranches={refs && (() => compareBranches(worktreeRefOf(worktree), refs))} services={services} />
  </>}>
    <ChangeList status={status} tree={tree} busy={!!git.running} worktree={worktreeRefOf(worktree)} discard={discard}
      stage={(group, paths) => { void mutate(group === "staged" ? "Unstage" : "Stage", group === "staged" ? "unstage" : "stage", paths) }} head={<>
        <div className="flex min-h-7 items-center gap-1 px-2">
          <Button variant="ghost" size="xs" className="min-w-0 justify-start rounded-sm font-normal" aria-label={`Branch ${branch ?? "detached HEAD"}, switch branch`} disabled={!!git.running} onClick={() => setPicking(true)}>
            <GitBranchIcon /><span className="truncate">{branch ?? "Detached HEAD"}</span>
          </Button>
          <WorktreeActivity worktree={worktree} />
          <span className="flex-1" />
          {git.running && <span role="status" className="truncate text-xs text-muted-foreground">{git.running}…</span>}
          <SyncButton sync={sync} git={git} actions={actions} remotes={refs?.remote_names ?? []} confirm={setDialog} />
        </div>
        {operation && <OperationBar operation={operation} busy={!!git.running} confirm={setDialog}
          abort={() => git.run(abortLabel(operation), () => client.abort(operation))} />}
        <CommitBox message={message} setMessage={setMessage} branch={branch} primary={primary} blocker={blocker} commit={mode => { void commit(mode) }}
          undoBlocked={git.running ? `Wait for ${git.running} to finish` : null} undo={undo} />
        {status?.remote && <RepoPullRequests key={`${status.remote.host}/${status.remote.path}`} host={status.remote.host} repo={status.remote.path} branch={branch} creation={{ client, refs, git, worktree }} />}
        {drafts && <div className="px-2 pb-2"><Notice tone="info">Unsaved editor drafts are not included. Stage reads files from disk.</Notice></div>}
        {status?.truncated && <div className="px-2 pb-2"><Notice tone="info">Status is truncated. Group actions affect only the files shown.</Notice></div>}
        {!status && <p className="wb-empty">Loading changes…</p>}
      </>} />
    <GitOutputPanel git={git} />
    {picking && <BranchPicker refs={refs} close={() => setPicking(false)} choose={choose} />}
    {dialog && <WorkbenchDialog action={dialog} close={() => setDialog(null)} />}
    {publishing && status && <PublishForm tree={{ ...worktree, remote: status.remote }} destination={publishing} close={() => setPublishing(null)} />}
  </Section>
}
