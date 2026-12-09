import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react"
import { ChevronDownIcon, ChevronRightIcon, RefreshCwIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { Field, Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import type { HubProject, HubProjectsReply, ProjectFolder, ProjectRef } from "@/hub-projects/api"
import { folderKey, foldersByMachine, machineName, otherProjects, shortProjectId, staleFolders } from "@/hub-projects/model"
import {
  ALIASES,
  BIND_TO,
  bindTo,
  CANCEL,
  DELETE,
  DELETE_DETAIL,
  deleteTitle,
  DESCRIPTION,
  EDIT,
  folderCount,
  folderStateLabel,
  HIDE_FOLDERS,
  KEEP_BOUND,
  KEEP_SEPARATE,
  KIND_LABELS,
  LOADING_PROJECTS,
  looksAlike,
  machineFolders,
  MERGE,
  MERGE_INTO,
  mergeDetail,
  mergeNamed,
  mergeTitle,
  NAME,
  NAME_REQUIRED,
  NEEDS_REVIEW,
  NEEDS_REVIEW_DETAIL,
  NO_PROJECTS,
  NOT_MANAGED,
  PROJECTS_DETAIL,
  PROJECTS_TITLE,
  REFRESH,
  rootCount,
  SAVE,
  SAVING,
  SHOW_FOLDERS,
  SPLIT,
  SPLIT_DETAIL,
  STALE_DETAIL,
  suggestedFor,
  UNBIND,
  UNBOUND_DETAIL,
  UNBOUND_TITLE,
} from "@/hub-projects/text"
import { useApp, type HubProjectsOutcome } from "@/store"

const ACTION = "pointer-coarse:min-h-11"

/** Runs one change, saying on the page why it was refused. Answers whether it was done. */
type Run = (change: Promise<HubProjectsOutcome>) => Promise<boolean>

/** What this page may decide for a folder. */
function useFolderDecisions() {
  const bind = useApp((state) => state.bindHubFolder)
  const unbind = useApp((state) => state.unbindHubFolder)
  const split = useApp((state) => state.splitHubFolder)
  return { bind, unbind, split }
}

function folderTone(folder: ProjectFolder): PillTone {
  switch (folder.state) {
    case "bound":
      return folder.decided_by === "operator" ? "ok" : "muted"
    case "suggested":
    case "pending":
      return "busy"
    case "stale":
      return "warn"
    default:
      return "muted"
  }
}

function FolderLine({ folder, children }: { folder: ProjectFolder; children?: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
      <span className="font-mono text-sm break-all" title={folder.local_id}>{folder.path}</span>
      <StatusPill size="sm" tone={folderTone(folder)} label={folderStateLabel(folder.state, folder.decided_by)} data-testid="hub-project-folder-state" />
      {children}
    </div>
  )
}

/** The menu of projects a folder or project may go to, each picked at once. */
function ProjectPicker({ label, projects, onPick, testId }: { label: string; projects: HubProject[]; onPick: (project: HubProject) => void; testId: string }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button size="sm" variant="outline" className={ACTION} disabled={projects.length === 0} data-testid={testId}>
          {label}
          <ChevronDownIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start">
        {projects.map((project) => (
          <DropdownMenuItem key={project.id} onSelect={() => onPick(project)} data-testid={`${testId}-option`} data-project={project.id}>
            {project.name}
            <span className="ml-auto font-mono text-xs text-muted-foreground">{shortProjectId(project.id)}</span>
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** A folder's own decisions: bind it elsewhere, keep it apart from every project, or give it a project of its own. */
function FolderActions({ folder, reply, project, run }: { folder: ProjectFolder; reply: HubProjectsReply; project: string | null; run: Run }) {
  const decide = useFolderDecisions()
  if (!folder.managed) return <p className="text-xs text-muted-foreground" data-testid="hub-project-folder-unmanaged">{NOT_MANAGED}</p>
  return (
    <div className="flex flex-wrap gap-2">
      <ProjectPicker label={BIND_TO} projects={otherProjects(reply, project)} onPick={(target) => void run(decide.bind(folder, target.id))} testId="hub-project-folder-bind" />
      {folder.state !== "refused" && (
        <Button size="sm" variant="outline" className={ACTION} onClick={() => void run(decide.unbind(folder))} data-testid="hub-project-folder-unbind">{UNBIND}</Button>
      )}
      <Button size="sm" variant="outline" className={ACTION} title={SPLIT_DETAIL} onClick={() => void run(decide.split(folder))} data-testid="hub-project-folder-split">{SPLIT}</Button>
    </div>
  )
}

function FolderRow({ folder, reply, project, run }: { folder: ProjectFolder; reply: HubProjectsReply; project: string | null; run: Run }) {
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="hub-project-folder" data-folder={folderKey(folder)}>
      <FolderLine folder={folder} />
      <FolderActions folder={folder} reply={reply} project={project} run={run} />
    </li>
  )
}

/** Folders by the machine that holds them, each machine under its name. */
function MachineFolders({ folders, reply, project, run }: { folders: ProjectFolder[]; reply: HubProjectsReply; project: string | null; run: Run }) {
  return (
    <div className="flex flex-col gap-2">
      {foldersByMachine(folders).map((machine) => (
        <div key={machine.node ?? ""} className="flex flex-col" data-testid="hub-project-machine" data-node={machine.node ?? ""}>
          <h4 className="text-xs font-medium text-muted-foreground">{machine.name}</h4>
          <ul className="flex flex-col divide-y">
            {machine.folders.map((folder) => <FolderRow key={folderKey(folder)} folder={folder} reply={reply} project={project} run={run} />)}
          </ul>
        </div>
      ))}
    </div>
  )
}

/** Renames or describes a project in place. */
function ProjectForm({ project, run, onClose }: { project: HubProject; run: Run; onClose: () => void }) {
  const id = useId()
  const change = useApp((state) => state.changeHubProject)
  const [name, setName] = useState(project.name)
  const [description, setDescription] = useState(project.description)
  const [checked, setChecked] = useState(false)
  const [saving, setSaving] = useState(false)
  const problem = checked && name.trim() === "" ? NAME_REQUIRED : null
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (name.trim() === "") return
    setSaving(true)
    const done = await run(change(project, {
      ...(name.trim() === project.name ? {} : { name: name.trim() }),
      ...(description.trim() === project.description ? {} : { description: description.trim() }),
    }))
    setSaving(false)
    if (done) onClose()
  }
  return (
    <form className="flex flex-col gap-3" onSubmit={(event) => void submit(event)} noValidate data-testid="hub-project-form">
      <Field id={`${id}-name`} label={NAME} problem={problem}>
        <Input id={`${id}-name`} autoComplete="off" value={name} onChange={(event) => setName(event.target.value)} aria-invalid={problem !== null} className={ACTION} data-testid="hub-project-name-input" />
      </Field>
      <Field id={`${id}-description`} label={DESCRIPTION} problem={null}>
        <Textarea id={`${id}-description`} value={description} onChange={(event) => setDescription(event.target.value)} rows={2} data-testid="hub-project-description-input" />
      </Field>
      <div className="flex gap-2">
        <Button type="submit" size="sm" disabled={saving} className={ACTION} data-testid="hub-project-save">{saving ? SAVING : SAVE}</Button>
        <Button type="button" size="sm" variant="outline" className={ACTION} onClick={onClose}>{CANCEL}</Button>
      </div>
    </form>
  )
}

function ProjectCard({ project, reply, run }: { project: HubProject; reply: HubProjectsReply; run: Run }) {
  const remove = useApp((state) => state.deleteHubProject)
  const merge = useApp((state) => state.mergeHubProjects)
  const [open, setOpen] = useState(false)
  const [editing, setEditing] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const [mergeTarget, setMergeTarget] = useState<HubProject | null>(null)
  const machines = foldersByMachine(project.folders)
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon
  return (
    <li className="flex flex-col gap-2 rounded-lg border p-3" data-testid="hub-project" data-project={project.id}>
      {editing ? <ProjectForm project={project} run={run} onClose={() => setEditing(false)} /> : (
        <div className="flex flex-col gap-1">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="font-medium break-words" data-testid="hub-project-name">{project.name}</span>
            <span className="font-mono text-xs text-muted-foreground" title={project.id}>{shortProjectId(project.id)}</span>
            <StatusPill size="sm" label={KIND_LABELS[project.kind]} />
          </div>
          {project.description && <p className="text-sm text-muted-foreground" data-testid="hub-project-description">{project.description}</p>}
          {project.evidence.remotes.map((remote) => <span key={remote} className="font-mono text-xs break-all text-muted-foreground" data-testid="hub-project-remote">{remote}</span>)}
          <p className="text-xs text-muted-foreground" data-testid="hub-project-counts">
            {[...machines.map((machine) => machineFolders(machine.name, machine.folders.length)), ...(project.evidence.roots > 0 ? [rootCount(project.evidence.roots)] : [])].join(" · ") || folderCount(0)}
          </p>
          {project.aliases.length > 0 && <p className="font-mono text-xs break-all text-muted-foreground">{`${ALIASES}: ${project.aliases.join(", ")}`}</p>}
        </div>
      )}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="ghost" className={ACTION} aria-expanded={open} disabled={project.folders.length === 0} onClick={() => setOpen(!open)} data-testid="hub-project-toggle">
          <Chevron />
          {`${open ? HIDE_FOLDERS : SHOW_FOLDERS} (${project.folders.length})`}
        </Button>
        {!editing && <Button size="sm" variant="outline" className={ACTION} onClick={() => setEditing(true)} data-testid="hub-project-edit">{EDIT}</Button>}
        <ProjectPicker label={MERGE_INTO} projects={otherProjects(reply, project.id)} onPick={setMergeTarget} testId="hub-project-merge" />
        <Button size="sm" variant="outline" className={ACTION} onClick={() => setDeleting(true)} data-testid="hub-project-delete">{DELETE}</Button>
      </div>
      {open && <MachineFolders folders={project.folders} reply={reply} project={project.id} run={run} />}
      <ConfirmAction
        open={deleting}
        onOpenChange={setDeleting}
        title={deleteTitle(project.name)}
        detail={DELETE_DETAIL}
        confirm={DELETE}
        onConfirm={() => void run(remove(project))}
        testId="hub-project-delete-confirm"
      />
      <ConfirmAction
        open={mergeTarget !== null}
        onOpenChange={(next) => { if (!next) setMergeTarget(null) }}
        title={mergeTitle(project.name, mergeTarget?.name ?? "")}
        detail={mergeDetail(project.name, mergeTarget?.name ?? "")}
        confirm={MERGE}
        destructive={false}
        onConfirm={() => { if (mergeTarget) void run(merge(project.id, mergeTarget.id)) }}
        testId="hub-project-merge-confirm"
      />
    </li>
  )
}

/** A merge the evidence suggests, which the user confirms before it happens. */
function MergeSuggestion({ from, into, run }: { from: ProjectRef; into: ProjectRef; run: Run }) {
  const merge = useApp((state) => state.mergeHubProjects)
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="hub-project-review-merge" data-from={from.id} data-into={into.id}>
      <p className="text-sm">{looksAlike(from.name, into.name)}</p>
      <div className="flex flex-wrap gap-2">
        <ConfirmAction title={mergeTitle(from.name, into.name)} detail={mergeDetail(from.name, into.name)} confirm={MERGE} destructive={false} onConfirm={() => void run(merge(from.id, into.id))} testId="hub-project-review-merge-confirm">
          <Button size="sm" variant="outline" className={ACTION} data-testid="hub-project-review-merge-start">{mergeNamed(from.name, into.name)}</Button>
        </ConfirmAction>
      </div>
    </li>
  )
}

/** A suggested or pending folder, with a button for each project it looks like. */
function FolderSuggestion({ folder, run }: { folder: ProjectFolder; run: Run }) {
  const decide = useFolderDecisions()
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="hub-project-review-folder" data-folder={folderKey(folder)}>
      <FolderLine folder={folder}><span className="text-xs text-muted-foreground">{machineName(folder)}</span></FolderLine>
      <p className="text-xs text-muted-foreground">{suggestedFor(folder.candidates.map((candidate) => candidate.name))}</p>
      {folder.managed ? (
        <div className="flex flex-wrap gap-2">
          {folder.candidates.map((candidate) => (
            <Button key={candidate.id} size="sm" className={ACTION} onClick={() => void run(decide.bind(folder, candidate.id))} data-testid="hub-project-review-bind" data-project={candidate.id}>{bindTo(candidate.name)}</Button>
          ))}
          <Button size="sm" variant="outline" className={ACTION} onClick={() => void run(decide.unbind(folder))} data-testid="hub-project-review-keep-separate">{KEEP_SEPARATE}</Button>
          <Button size="sm" variant="outline" className={ACTION} title={SPLIT_DETAIL} onClick={() => void run(decide.split(folder))} data-testid="hub-project-review-split">{SPLIT}</Button>
        </div>
      ) : <p className="text-xs text-muted-foreground">{NOT_MANAGED}</p>}
    </li>
  )
}

/** A bound folder whose history stopped matching its project's. */
function StaleFolder({ folder, project, run }: { folder: ProjectFolder; project: HubProject; run: Run }) {
  const decide = useFolderDecisions()
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="hub-project-review-stale" data-folder={folderKey(folder)}>
      <FolderLine folder={folder}><span className="text-xs text-muted-foreground">{`${machineName(folder)} · ${project.name}`}</span></FolderLine>
      <p className="text-xs text-muted-foreground">{STALE_DETAIL}</p>
      {folder.managed ? (
        <div className="flex flex-wrap gap-2">
          <Button size="sm" className={ACTION} onClick={() => void run(decide.bind(folder, project.id))} data-testid="hub-project-review-keep-bound">{KEEP_BOUND}</Button>
          <Button size="sm" variant="outline" className={ACTION} onClick={() => void run(decide.unbind(folder))} data-testid="hub-project-review-unbind">{UNBIND}</Button>
          <Button size="sm" variant="outline" className={ACTION} title={SPLIT_DETAIL} onClick={() => void run(decide.split(folder))} data-testid="hub-project-review-split">{SPLIT}</Button>
        </div>
      ) : <p className="text-xs text-muted-foreground">{NOT_MANAGED}</p>}
    </li>
  )
}

function NeedsReview({ reply, run }: { reply: HubProjectsReply; run: Run }) {
  const review = useApp((state) => state.hubProjectsReview)
  const stale = staleFolders(reply)
  const folders = review?.folders ?? []
  const merges = review?.merges ?? []
  if (folders.length + stale.length + merges.length === 0) return null
  return (
    <Section title={NEEDS_REVIEW} detail={NEEDS_REVIEW_DETAIL} testId="hub-projects-review">
      <ul className="flex flex-col divide-y">
        {folders.map((folder) => <FolderSuggestion key={folderKey(folder)} folder={folder} run={run} />)}
        {stale.map(({ folder, project }) => <StaleFolder key={folderKey(folder)} folder={folder} project={project} run={run} />)}
        {merges.map(({ from, into }) => <MergeSuggestion key={`${from.id}-${into.id}`} from={from} into={into} run={run} />)}
      </ul>
    </Section>
  )
}

/** The hub's projects across every machine it manages: what needs a decision first, then each project with its
 * folders by machine, then the folders kept apart from every project. */
export function HubProjectsPage() {
  const reply = useApp((state) => state.hubProjects)
  const error = useApp((state) => state.hubProjectsError)
  const refresh = useApp((state) => state.refreshHubProjects)
  const [failure, setFailure] = useState<string | null>(null)
  useEffect(() => {
    void refresh()
  }, [refresh])
  const run: Run = async (change) => {
    setFailure(null)
    const outcome = await change
    if (!outcome.done && outcome.message !== "") setFailure(outcome.message)
    return outcome.done
  }
  return (
    <>
      <PageHeader
        title={PROJECTS_TITLE}
        topic="projects"
        description={PROJECTS_DETAIL}
        actions={
          <Button size="sm" variant="outline" className={ACTION} onClick={() => void refresh()} title={REFRESH} data-testid="hub-projects-refresh">
            <RefreshCwIcon />
            <span className="max-sm:sr-only">{REFRESH}</span>
          </Button>
        }
      />
      {(failure ?? error) && <Notice tone="danger" role="alert" data-testid="hub-projects-failed">{failure ?? error}</Notice>}
      {reply === null ? (!error && <p className="text-sm text-muted-foreground">{LOADING_PROJECTS}</p>) : (
        <div className="flex flex-col gap-6" data-testid="hub-projects">
          <NeedsReview reply={reply} run={run} />
          {reply.projects.length === 0
            ? <p className="text-sm text-muted-foreground" data-testid="hub-projects-empty">{NO_PROJECTS}</p>
            : (
              <ul className="flex flex-col gap-2">
                {reply.projects.map((project) => <ProjectCard key={project.id} project={project} reply={reply} run={run} />)}
              </ul>
            )}
          {reply.unbound.length > 0 && (
            <Section title={UNBOUND_TITLE} detail={UNBOUND_DETAIL} testId="hub-projects-unbound">
              <MachineFolders folders={reply.unbound} reply={reply} project={null} run={run} />
            </Section>
          )}
        </div>
      )}
    </>
  )
}
