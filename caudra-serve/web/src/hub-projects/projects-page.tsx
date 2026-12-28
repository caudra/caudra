import { useEffect, useId, useRef, useState, type ComponentProps, type FormEvent, type ReactNode, type RefObject } from "react"
import { cn } from "cn"
import {
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  EllipsisIcon,
  FolderGitIcon,
  FolderIcon,
  GitBranchIcon,
  GitMergeIcon,
  LinkIcon,
  PencilIcon,
  RefreshCwIcon,
  SplitIcon,
  Trash2Icon,
  UnlinkIcon,
  type LucideIcon,
} from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuPortal,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { Field, Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { pressedOutsideControls } from "#web/components/surfaces/list-card"
import { MachineMark } from "#web/nodes/machine-mark"
import type { HubProject, HubProjectsReply, ProjectFolder, ProjectRef } from "@/hub-projects/api"
import { folderKey, foldersByMachine, machineName, otherProjects, shortProjectId, staleFolders } from "@/hub-projects/model"
import { SELF_NODE } from "@/lib/node"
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
const ICON_ACTION = "shrink-0 pointer-coarse:size-11"
const KIND_ICONS: Record<HubProject["kind"], LucideIcon> = { git: GitBranchIcon, folder: FolderIcon }
const SEPARATOR = " · "

export const editNamed = (name: string) => `${EDIT} ${name}`
export const moreFor = (name: string) => `More actions for ${name}`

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
    <div className="flex min-h-8 min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
      <span className="min-w-0 font-mono text-sm break-all" title={folder.local_id}>{folder.path}</span>
      <StatusPill size="sm" tone={folderTone(folder)} label={folderStateLabel(folder.state, folder.decided_by)} data-testid="hub-project-folder-state" />
      {children}
    </div>
  )
}

function MoreMenu({ label, dialog, testId, children }: { label: string; dialog?: RefObject<boolean>; testId?: string; children: ReactNode }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-sm" className={ICON_ACTION} aria-label={label} title={label} data-testid={testId}>
          <EllipsisIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        onCloseAutoFocus={(event) => {
          if (dialog?.current) event.preventDefault()
          if (dialog) dialog.current = false
        }}
      >
        {children}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function ProjectSubmenu({ label, icon: Icon, projects, onPick, testId }: { label: string; icon: LucideIcon; projects: HubProject[]; onPick: (project: HubProject) => void; testId: string }) {
  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger disabled={projects.length === 0} data-testid={testId}>
        <Icon aria-hidden />
        {label}
      </DropdownMenuSubTrigger>
      <DropdownMenuPortal>
        <DropdownMenuSubContent className="max-h-72 max-w-80 overflow-y-auto">
          {projects.map((project) => (
            <DropdownMenuItem key={project.id} onSelect={() => onPick(project)} data-testid={`${testId}-option`} data-project={project.id}>
              <span className="min-w-0 truncate">{project.name}</span>
              <span className="ml-auto font-mono text-xs text-muted-foreground">{shortProjectId(project.id)}</span>
            </DropdownMenuItem>
          ))}
        </DropdownMenuSubContent>
      </DropdownMenuPortal>
    </DropdownMenuSub>
  )
}

function SplitItem({ onSelect, testId }: { onSelect: () => void; testId: string }) {
  return (
    <DropdownMenuItem title={SPLIT_DETAIL} onSelect={onSelect} data-testid={testId}>
      <SplitIcon aria-hidden />
      {SPLIT}
    </DropdownMenuItem>
  )
}

/** A folder's own decisions: bind it elsewhere, keep it apart from every project, or give it a project of its own. */
function FolderMenu({ folder, reply, project, run }: { folder: ProjectFolder; reply: HubProjectsReply; project: string | null; run: Run }) {
  const decide = useFolderDecisions()
  return (
    <MoreMenu label={moreFor(folder.path)} testId="hub-project-folder-more">
      <ProjectSubmenu label={BIND_TO} icon={LinkIcon} projects={otherProjects(reply, project)} onPick={(target) => void run(decide.bind(folder, target.id))} testId="hub-project-folder-bind" />
      {folder.state !== "refused" && (
        <DropdownMenuItem onSelect={() => void run(decide.unbind(folder))} data-testid="hub-project-folder-unbind">
          <UnlinkIcon aria-hidden />
          {UNBIND}
        </DropdownMenuItem>
      )}
      <SplitItem onSelect={() => void run(decide.split(folder))} testId="hub-project-folder-split" />
    </MoreMenu>
  )
}

/** Folders by machine. Each machine's name stays in sight where the folders stand on the page rather than in a project's card. */
function MachineFolders({ folders, reply, project, run }: { folders: ProjectFolder[]; reply: HubProjectsReply; project: string | null; run: Run }) {
  return (
    <div className="flex flex-col gap-3">
      {foldersByMachine(folders).map((machine) => {
        const name = <h4 className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground"><MachineMark node={machine.node ?? SELF_NODE} className="size-3" />{machine.name}</h4>
        return (
          <div key={machine.node ?? ""} className="flex min-w-0 flex-col" data-testid="hub-project-machine" data-node={machine.node ?? ""}>
            {project === null ? <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1">{name}</Sticky> : name}
            {machine.folders.every((folder) => !folder.managed) && <p className="text-xs text-muted-foreground" data-testid="hub-project-folder-unmanaged">{NOT_MANAGED}</p>}
            <ul className="flex flex-col divide-y">
              {machine.folders.map((folder) => (
                <li key={folderKey(folder)} className="flex min-w-0 items-start gap-2 py-1" data-testid="hub-project-folder" data-folder={folderKey(folder)}>
                  <FolderLine folder={folder} />
                  {folder.managed && <FolderMenu folder={folder} reply={reply} project={project} run={run} />}
                </li>
              ))}
            </ul>
          </div>
        )
      })}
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
    <form className="flex flex-col gap-3 p-3" onSubmit={(event) => void submit(event)} noValidate data-testid="hub-project-form">
      <Field id={`${id}-name`} label={NAME} problem={problem}>
        <Input id={`${id}-name`} autoComplete="off" autoFocus value={name} onChange={(event) => setName(event.target.value)} aria-invalid={problem !== null} className={ACTION} data-testid="hub-project-name-input" />
      </Field>
      <Field id={`${id}-description`} label={DESCRIPTION} problem={null}>
        <Textarea id={`${id}-description`} value={description} onChange={(event) => setDescription(event.target.value)} rows={2} data-testid="hub-project-description-input" />
      </Field>
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" size="sm" variant="outline" className={ACTION} onClick={onClose}>{CANCEL}</Button>
        <Button type="submit" size="sm" disabled={saving} className={ACTION} data-testid="hub-project-save">{saving ? SAVING : SAVE}</Button>
      </div>
    </form>
  )
}

function projectFacts(project: HubProject) {
  const machines = foldersByMachine(project.folders).map((machine) => machineFolders(machine.name, machine.folders.length))
  return [
    KIND_LABELS[project.kind],
    ...(machines.length > 0 ? machines : [folderCount(0)]),
    ...(project.evidence.roots > 0 ? [rootCount(project.evidence.roots)] : []),
  ].join(SEPARATOR)
}

function ProjectCard({ project, reply, run }: { project: HubProject; reply: HubProjectsReply; run: Run }) {
  const remove = useApp((state) => state.deleteHubProject)
  const merge = useApp((state) => state.mergeHubProjects)
  const details = useId()
  const dialog = useRef(false)
  const [open, setOpen] = useState(false)
  const [editing, setEditing] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const [mergeTarget, setMergeTarget] = useState<HubProject | null>(null)
  const disclosable = project.folders.length + project.aliases.length > 0
  const shown = open && disclosable
  const Chevron = shown ? ChevronDownIcon : ChevronRightIcon
  const KindIcon = KIND_ICONS[project.kind]
  return (
    <li className="flex min-w-0 flex-col rounded-lg border bg-card text-card-foreground focus-within:border-ring" data-testid="hub-project" data-project={project.id}>
      {editing ? <ProjectForm project={project} run={run} onClose={() => setEditing(false)} /> : (
        <div
          className={cn("flex min-w-0 items-start gap-2 rounded-lg p-2.5", disclosable && "cursor-pointer hover:bg-accent/40")}
          onClick={disclosable ? (event) => { if (pressedOutsideControls(event)) setOpen(!open) } : undefined}
        >
          <span aria-hidden className="flex h-8 w-6 shrink-0 items-center justify-center text-muted-foreground">
            <KindIcon className="size-4" />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1">
              {disclosable ? (
                <button
                  type="button"
                  className="flex min-w-0 items-start gap-1 text-left font-medium wrap-anywhere underline-offset-2 hover:underline"
                  aria-expanded={shown}
                  aria-controls={shown ? details : undefined}
                  onClick={() => setOpen(!open)}
                  data-testid="hub-project-toggle"
                >
                  <span className="min-w-0" data-testid="hub-project-name">{project.name}</span>
                  <Chevron aria-hidden className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
                </button>
              ) : <span className="min-w-0 font-medium wrap-anywhere" data-testid="hub-project-name">{project.name}</span>}
              <span className="font-mono text-xs text-muted-foreground" title={project.id}>{shortProjectId(project.id)}</span>
            </div>
            {project.description && <p className="text-sm wrap-anywhere text-muted-foreground" data-testid="hub-project-description">{project.description}</p>}
            <p className="text-xs wrap-anywhere text-muted-foreground" data-testid="hub-project-counts">{projectFacts(project)}</p>
            {project.evidence.remotes.map((remote) => <span key={remote} className="font-mono text-xs break-all text-muted-foreground" data-testid="hub-project-remote">{remote}</span>)}
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <Button variant="ghost" size="icon-sm" className={ICON_ACTION} aria-label={editNamed(project.name)} title={EDIT} onClick={() => setEditing(true)} data-testid="hub-project-edit">
              <PencilIcon />
            </Button>
            <MoreMenu label={moreFor(project.name)} dialog={dialog} testId="hub-project-more">
              <ProjectSubmenu label={MERGE_INTO} icon={GitMergeIcon} projects={otherProjects(reply, project.id)} onPick={(target) => { dialog.current = true; setMergeTarget(target) }} testId="hub-project-merge" />
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => { dialog.current = true; setDeleting(true) }} data-testid="hub-project-delete">
                <Trash2Icon aria-hidden />
                {DELETE}
              </DropdownMenuItem>
            </MoreMenu>
          </div>
        </div>
      )}
      {shown && (
        <div id={details} className="flex min-w-0 flex-col gap-3 border-t px-3 py-2.5" data-testid="hub-project-details">
          {project.aliases.length > 0 && <p className="font-mono text-xs break-all text-muted-foreground">{`${ALIASES}: ${project.aliases.join(", ")}`}</p>}
          {project.folders.length > 0 && <MachineFolders folders={project.folders} reply={reply} project={project.id} run={run} />}
        </div>
      )}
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

function DecisionRow({ actions, children, ...props }: { actions: ReactNode; children: ReactNode } & ComponentProps<"li">) {
  return (
    <li className="flex min-w-0 flex-wrap items-start gap-x-3 gap-y-2 py-2.5" {...props}>
      <div className="flex min-w-0 flex-1 basis-64 flex-col gap-1">{children}</div>
      {actions && <div className="ml-auto flex flex-wrap items-center justify-end gap-2">{actions}</div>}
    </li>
  )
}

/** A merge the evidence suggests, which the user confirms before it happens. */
function MergeSuggestion({ from, into, run }: { from: ProjectRef; into: ProjectRef; run: Run }) {
  const merge = useApp((state) => state.mergeHubProjects)
  return (
    <DecisionRow
      data-testid="hub-project-review-merge"
      data-from={from.id}
      data-into={into.id}
      actions={
        <ConfirmAction title={mergeTitle(from.name, into.name)} detail={mergeDetail(from.name, into.name)} confirm={MERGE} destructive={false} onConfirm={() => void run(merge(from.id, into.id))} testId="hub-project-review-merge-confirm">
          <Button size="sm" className={ACTION} aria-label={mergeNamed(from.name, into.name)} data-testid="hub-project-review-merge-start">
            <GitMergeIcon />
            {MERGE}
          </Button>
        </ConfirmAction>
      }
    >
      <p className="flex min-h-8 items-center text-sm wrap-anywhere">{looksAlike(from.name, into.name)}</p>
    </DecisionRow>
  )
}

/** A suggested or pending folder, with a button for each project it looks like. */
function FolderSuggestion({ folder, run }: { folder: ProjectFolder; run: Run }) {
  const decide = useFolderDecisions()
  return (
    <DecisionRow
      data-testid="hub-project-review-folder"
      data-folder={folderKey(folder)}
      actions={folder.managed && (
        <>
          <Button size="sm" variant="outline" className={ACTION} onClick={() => void run(decide.unbind(folder))} data-testid="hub-project-review-keep-separate">
            <UnlinkIcon />
            {KEEP_SEPARATE}
          </Button>
          {folder.candidates.map((candidate) => (
            <Button key={candidate.id} size="sm" className={cn(ACTION, "max-w-full")} onClick={() => void run(decide.bind(folder, candidate.id))} data-testid="hub-project-review-bind" data-project={candidate.id}>
              <LinkIcon />
              <span className="truncate">{bindTo(candidate.name)}</span>
            </Button>
          ))}
          <MoreMenu label={moreFor(folder.path)}>
            <SplitItem onSelect={() => void run(decide.split(folder))} testId="hub-project-review-split" />
          </MoreMenu>
        </>
      )}
    >
      <FolderLine folder={folder}><span className="text-xs text-muted-foreground">{machineName(folder)}</span></FolderLine>
      {folder.candidates.length === 0 && <p className="text-xs text-muted-foreground">{suggestedFor([])}</p>}
      {!folder.managed && <p className="text-xs text-muted-foreground">{NOT_MANAGED}</p>}
    </DecisionRow>
  )
}

/** A bound folder whose history stopped matching its project's. */
function StaleFolder({ folder, project, run }: { folder: ProjectFolder; project: HubProject; run: Run }) {
  const decide = useFolderDecisions()
  return (
    <DecisionRow
      data-testid="hub-project-review-stale"
      data-folder={folderKey(folder)}
      actions={folder.managed && (
        <>
          <Button size="sm" variant="outline" className={ACTION} onClick={() => void run(decide.unbind(folder))} data-testid="hub-project-review-unbind">
            <UnlinkIcon />
            {UNBIND}
          </Button>
          <Button size="sm" className={ACTION} onClick={() => void run(decide.bind(folder, project.id))} data-testid="hub-project-review-keep-bound">
            <CheckIcon />
            {KEEP_BOUND}
          </Button>
          <MoreMenu label={moreFor(folder.path)}>
            <SplitItem onSelect={() => void run(decide.split(folder))} testId="hub-project-review-split" />
          </MoreMenu>
        </>
      )}
    >
      <FolderLine folder={folder}><span className="text-xs wrap-anywhere text-muted-foreground">{`${machineName(folder)}${SEPARATOR}${project.name}`}</span></FolderLine>
      <p className="text-xs text-muted-foreground">{folder.managed ? STALE_DETAIL : NOT_MANAGED}</p>
    </DecisionRow>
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
      {reply === null ? (!error && <p role="status" className="text-sm text-muted-foreground">{LOADING_PROJECTS}</p>) : (
        <div className="flex flex-col gap-6" data-testid="hub-projects">
          <NeedsReview reply={reply} run={run} />
          {reply.projects.length === 0
            ? <EmptyState compact icon={FolderGitIcon} data-testid="hub-projects-empty">{NO_PROJECTS}</EmptyState>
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
