import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react"
import { BotIcon, DownloadIcon, LoaderCircleIcon, MessageSquareIcon, PlusIcon, RefreshCwIcon, SparklesIcon, TerminalIcon } from "lucide-react"

import { computerRefusal, type Computer, type ComputerRefusal } from "@/computers/api"
import type { ModelAccess, NodeStatus, Retention, SessionAccess, SessionTarget } from "@/computers/node-api"
import {
  accessSummary, ALLOW_MODELS, ANSWERING, canRunCaudra, CHANGE_ACCESS, choiceKey, DATA_MOVES, DOWNLOAD_BUILD, DOWNLOADING_BUILD, FOLDER, FOLDER_HINT, FOLDER_INVALID, folderOf, forwardCommand,
  forwardText, INCOMPLETE, INCOMPLETE_DETAIL, KEPT_INSIDE_NOTE, LOADING_SESSIONS, missingBuildText, MODEL_ACCESS, NEW_SESSION, NEW_SESSION_DETAIL, NO_ACCESS, NO_SESSIONS, NO_SPENDING,
  NODE_OUTDATED, NODE_REPAIR, NODE_UPDATE_RUNNING, NODE_UPDATE_STOPPED, nodeOutdated, nodeStateText, NOT_FOR_DISPOSABLE, NOT_FOR_LINKED_DISPOSABLE, OLDER_SESSIONS, otherBuildText, placeText, PROMPT, readyBuild, RESTART_COMPUTER,
  RUN_HERE, RUN_HERE_DETAIL, RUN_HERE_RESTARTS, RUN_HERE_STARTS, seenOf, START_COMPUTER, START_SESSION, TURN_OFF, TURN_OFF_CONFIRM, TURN_OFF_DETAIL, TURN_OFF_TITLE, TURN_ON, TURNING_ON, turnsText,
  UPDATE_NODE, UPDATING_NODE,
} from "@/computers/sessions"
import { kindOf } from "@/computers/templates"
import { isUp } from "@/computers/text"
import { hostOf, targetOf, useComputerNode, useComputerSessions, useComputerTurn, type ComputerNodeView, type NodeBuildsView, type TurnControl } from "@/headless/use-computer-node"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { machineName, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ActionCard } from "#web/components/surfaces/action-card"
import { CopyValue } from "#web/components/surfaces/copy-value"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { TransferProgress } from "#web/components/surfaces/transfer-progress"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { When } from "#web/apps/manage/parts"
import { Field } from "#web/env/env-sections"
import { CANCEL } from "./create-dialog"
import { transferOf } from "./creation"
import { ModelAccessDialog, RetentionCards } from "./model-access-dialog"
import { FailedRead } from "./parts"
import { Confirm, Refusal, SessionView, TurnOptions } from "./session-view"

const TALL = "pointer-coarse:min-h-11"
const COMMAND = "the command"
const COPY_COMMAND = "Copy command"
const MS_PER_SECOND = 1000

/** Caudra inside `computer`: turning it on, the models it may use, and the sessions that run in it. Every call goes to
 * the hub, also for a computer of a linked machine. */
export function SessionsSection({ node, computer }: { node: NodeId; computer: Computer }) {
  const view = useComputerNode(node, computer)
  const { status, error, refresh } = view
  if (status === null) {
    if (error === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING_SESSIONS}</p>
    return (
      <div className="flex flex-col gap-4">
        {node === SELF_NODE ? <FailedRead refusal={error} retry={refresh} data-testid="computer-node-failed" /> : <Forwarding node={node} computer={computer} refusal={error} view={view} />}
        <KeptSessions node={node} computer={computer} />
      </div>
    )
  }
  if (status.state === "disabled" && !canRunCaudra(computer)) return <EmptyState compact icon={BotIcon}>{node === SELF_NODE ? NOT_FOR_DISPOSABLE : NOT_FOR_LINKED_DISPOSABLE}</EmptyState>
  return (
    <div className="flex flex-col gap-4">
      {error && <Refusal refusal={error} />}
      {status.state === "disabled" ? <TurnOn node={node} computer={computer} view={view} /> : <NodeCard node={node} computer={computer} view={view} status={status} />}
      <Sessions node={node} host={hostOf(node, status)} computer={computer} target={targetOf(node, computer.id, status)} access={view.funding?.access ?? null} quiet={status.state === "disabled"} />
    </div>
  )
}

/** The sessions the hub kept of `computer`, to read while the machine that holds it does not answer. */
export function KeptSessions({ node, computer }: { node: NodeId; computer: Computer }) {
  const hub = useHubId()
  const host = node === SELF_NODE ? hub : node
  return host && <Sessions node={node} host={host} computer={computer} target={null} access={null} quiet />
}

/** Why a linked machine does not let the hub reach the computer, and the command that does. */
function Forwarding({ node, computer, refusal, view }: { node: NodeId; computer: Computer; refusal: ComputerRefusal; view: ComputerNodeView }) {
  return (
    <div className="flex flex-col gap-2">
      <FailedRead refusal={refusal} retry={view.refresh} data-testid="computer-node-failed" />
      <ForwardCommand node={node} computer={computer} />
    </div>
  )
}

function ForwardCommand({ node, computer }: { node: NodeId; computer: Computer }) {
  const machine = useApp((state) => machineName(state, node))
  const hub = useHubId()
  return (
    hub && (
      <>
        <p className="text-sm">{forwardText(machine)}</p>
        <CopyValue value={forwardCommand(hub, computer.id)} what={COMMAND} label={COPY_COMMAND} icon={TerminalIcon} testId="computer-forward-command" />
      </>
    )
  )
}

/** The hub's own node ID, null until it told the page. */
function useHubId(): string | null {
  return useApp((state) => state.info?.node_id ?? null)
}

/** The build a machine lacks, with its download, or the progress of that download. */
export function BuildStatus({ node, view }: { node: NodeId; view: NodeBuildsView }) {
  const api = useApp((state) => state.computerNodeApi)
  const machine = useApp((state) => machineName(state, node))
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const { builds, hubBuilds, buildsError, refresh } = view
  if (buildsError) return <Refusal refusal={buildsError} data-testid="computer-builds-failed" />
  if (builds === null) return null
  if (hubBuilds !== null && hubBuilds.protocol !== builds.protocol) return <Notice tone="warning" data-testid="computer-builds-differ">{otherBuildText(machine)}</Notice>
  if (builds.archives.length > 0) return null
  if (builds.download.state === "downloading") return <TransferProgress title={DOWNLOADING_BUILD} transfer={transferOf(builds.download.progress)} data-testid="computer-build-progress" />
  const download = async () => {
    try {
      await api.builds(node, true)
      setRefusal(null)
      refresh()
    } catch (error) {
      setRefusal(computerRefusal(error))
    }
  }
  return (
    <>
      <Notice
        tone="info"
        data-testid="computer-build-missing"
        action={<Button size="sm" variant="outline" className={TALL} onClick={() => void download()} data-testid="computer-build-download"><DownloadIcon aria-hidden />{DOWNLOAD_BUILD}</Button>}
      >
        {missingBuildText(builds, machine)}
      </Notice>
      {builds.download.state === "failed" && <Notice tone="danger" role="alert" data-testid="computer-build-failed"><ServerText message={builds.download.error} /></Notice>}
      <Refusal refusal={refusal} />
    </>
  )
}

function Card({ title, pill, actions, children, testId }: { title: string; pill?: ReactNode; actions?: ReactNode; children: ReactNode; testId: string }) {
  const id = useId()
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2 rounded-xl border bg-card p-4 text-sm" data-testid={testId}>
      <div className="flex flex-wrap items-center gap-2">
        <h3 id={id} className="font-medium">{title}</h3>
        {pill}
        {actions && <span className="ml-auto flex flex-wrap items-center gap-2">{actions}</span>}
      </div>
      {children}
    </section>
  )
}

function TurnOn({ node, computer, view }: { node: NodeId; computer: Computer; view: ComputerNodeView }) {
  const turnOn = useApp((state) => state.turnOnCaudra)
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const archive = view.builds && readyBuild(view.builds, view.hubBuilds)
  const { unreached } = view
  const run = async () => {
    if (!archive) return
    setBusy(true)
    setRefusal(await turnOn(node, computer, archive))
    setBusy(false)
    view.refresh()
  }
  return (
    <Card title={RUN_HERE} testId="computer-node-off">
      <p>{RUN_HERE_DETAIL}</p>
      <p className="text-muted-foreground">{isUp(computer) ? RUN_HERE_RESTARTS : RUN_HERE_STARTS}</p>
      <p className="text-muted-foreground">{DATA_MOVES}</p>
      <p className="text-muted-foreground">{NO_SPENDING}</p>
      {unreached ? <Forwarding node={node} computer={computer} refusal={unreached} view={view} /> : <BuildStatus node={node} view={view} />}
      <Refusal refusal={refusal} data-testid="computer-node-refused" />
      {refusal && !unreached && node !== SELF_NODE && <ForwardCommand node={node} computer={computer} />}
      <Button className={`self-start ${TALL}`} disabled={!archive || unreached !== null || busy} aria-busy={busy} onClick={() => void run()} data-testid="computer-node-turn-on">
        {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <SparklesIcon aria-hidden />}
        {busy ? TURNING_ON : TURN_ON}
      </Button>
    </Card>
  )
}

type EnabledStatus = Exclude<NodeStatus, { state: "disabled" }>

function NodeCard({ node, computer, view, status }: { node: NodeId; computer: Computer; view: ComputerNodeView; status: EnabledStatus }) {
  const api = useApp((state) => state.computerNodeApi)
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const [turningOff, setTurningOff] = useState(false)
  const [choosing, setChoosing] = useState(false)
  const up = isUp(computer)
  const disposable = kindOf(computer) === "disposable"
  const { label, tone, detail } = nodeStateText(status, up, disposable)
  const unreached = status.state === "connected" ? null : view.unreached
  const outdated = nodeOutdated(status, view.builds)
  const archive = view.builds && readyBuild(view.builds, view.hubBuilds)
  const run = async (call: () => Promise<ComputerRefusal | null>) => {
    setBusy(true)
    setRefusal(await call())
    setBusy(false)
    view.refresh()
  }
  const calling = (call: () => Promise<void>) => run(() => call().then(() => null, computerRefusal))
  const seen = seenOf(computer)
  const update = () => calling(async () => { if (archive && seen) await api.update(node, seen, status.enrollment, archive, up) })
  const restart = () => run(async () => (up ? await stop(node, computer.name) : null) ?? (await start(node, computer.name)))
  return (
    <>
      <Card
        title={RUN_HERE}
        testId="computer-node"
        pill={<StatusPill size="sm" tone={tone} label={label} data-testid="computer-node-state" data-state={status.state} />}
        actions={<Button size="sm" variant="ghost" className={TALL} disabled={busy} onClick={() => setTurningOff(true)} data-testid="computer-node-turn-off">{TURN_OFF}</Button>}
      >
        {detail && !(unreached && up) && <p className="text-muted-foreground">{detail}</p>}
        {(outdated || status.repair) && (
          <Notice
            tone="warning"
            data-testid="computer-node-outdated"
            action={
              <Button size="sm" variant="outline" className={TALL} disabled={busy || !archive} aria-busy={busy} onClick={() => void update()} data-testid="computer-node-update">
                <RefreshCwIcon aria-hidden />
                {busy ? UPDATING_NODE : UPDATE_NODE}
              </Button>
            }
          >
            <span>{status.repair ? NODE_REPAIR : NODE_OUTDATED}</span>
            <span>{up ? NODE_UPDATE_RUNNING : NODE_UPDATE_STOPPED}</span>
          </Notice>
        )}
        {unreached ? <Forwarding node={node} computer={computer} refusal={unreached} view={view} /> : <BuildStatus node={node} view={view} />}
        {!disposable && !(unreached && up) && (status.state === "registered" || status.state === "disconnected") && (
          <Button size="sm" variant="outline" className={`self-start ${TALL}`} disabled={busy} aria-busy={busy} onClick={() => void restart()} data-testid="computer-node-restart">
            {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
            {up ? RESTART_COMPUTER : START_COMPUTER}
          </Button>
        )}
        <Refusal refusal={refusal} data-testid="computer-node-refused" />
      </Card>
      {view.funding && (
        <Card
          title={MODEL_ACCESS}
          testId="computer-models"
          actions={<Button size="sm" variant={view.funding.access ? "outline" : "default"} className={TALL} onClick={() => setChoosing(true)} data-testid="computer-models-change">{view.funding.access ? CHANGE_ACCESS : ALLOW_MODELS}</Button>}
        >
          <p className="text-muted-foreground" data-testid="computer-models-summary">{view.funding.access ? accessSummary(view.funding.access) : NO_ACCESS}</p>
        </Card>
      )}
      {choosing && view.funding && <ModelAccessDialog funding={view.funding} close={() => setChoosing(false)} saved={view.refresh} />}
      <Confirm
        open={turningOff}
        close={() => setTurningOff(false)}
        title={TURN_OFF_TITLE}
        detail={TURN_OFF_DETAIL}
        label={TURN_OFF_CONFIRM}
        confirm={() => void calling(() => api.disable(node, computer.id, status.enrollment))}
        testId="computer-node-turn-off-confirm"
      />
    </>
  )
}

/** The computer's sessions, one of them open, or the form for a new one. With none, `quiet` shows nothing. */
function Sessions({ node, host, computer, target, access, quiet }: { node: NodeId; host: string; computer: Computer; target: SessionTarget | null; access: ModelAccess | null; quiet: boolean }) {
  const machine = useApp((state) => machineName(state, node))
  const { sessions, answering, more, error, older, refresh } = useComputerSessions(node, host, computer.id)
  const control = useComputerTurn(host, computer.id)
  const [open, setOpen] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const picks = useApp((state) => state.computerServerPicks)
  const pick = useApp((state) => state.pickComputerServers)
  const ready = target !== null && access !== null
  const place = placeText(computer.name, machine)
  const { attach } = control
  const following = control.turn?.session === open && control.turn?.status.state === "running"
  useEffect(() => {
    if (open !== null && !following && answering.includes(open)) attach(open)
  }, [open, answering, following, attach])
  if (open !== null)
    return (
      <SessionView
        key={open}
        node={node}
        host={host}
        id={computer.id}
        session={open}
        entry={sessions?.find((entry) => entry.session === open) ?? null}
        target={target}
        access={access}
        servers={picks[open] ?? []}
        chooseServers={(servers) => pick(open, servers)}
        control={control.turn?.session === open ? control : { ...control, turn: null, past: [], error: null }}
        back={() => { setOpen(null); refresh() }}
        place={place}
      />
    )
  if (creating && target && access)
    return <NewSession target={target} access={access} control={control} place={place} close={() => setCreating(false)} started={(session, servers) => { pick(session, servers); setCreating(false); setOpen(session); refresh() }} />
  const unlisted = answering.filter((session) => !sessions?.some((entry) => entry.session === session))
  const empty = sessions !== null && sessions.length === 0 && unlisted.length === 0
  if (quiet && (empty || sessions === null)) return null
  return (
    <div className="flex flex-col gap-2">
      <Refusal refusal={error} data-testid="computer-sessions-failed" />
      {empty && ready && <ActionCard icon={PlusIcon} title={NEW_SESSION} detail={NEW_SESSION_DETAIL} onClick={() => setCreating(true)} data-testid="computer-session-new" />}
      {empty && !ready && <EmptyState compact icon={MessageSquareIcon}>{NO_SESSIONS}</EmptyState>}
      {!empty && ready && <Button size="sm" className={`self-start ${TALL}`} onClick={() => setCreating(true)} data-testid="computer-session-new"><PlusIcon aria-hidden />{NEW_SESSION}</Button>}
      <ul className="flex flex-col gap-2" data-testid="computer-sessions">
        {unlisted.map((session) => (
          <ListCard key={session} icon={MessageSquareIcon} title={session} pills={<StatusPill size="sm" tone="busy" label={ANSWERING} />} onOpen={() => setOpen(session)} wholeCard data-testid="computer-session-row" data-session={session} />
        ))}
        {sessions?.map((entry) => (
          <ListCard
            key={`${entry.enrollment}-${entry.session}`}
            icon={MessageSquareIcon}
            title={entry.title || entry.session}
            pills={
              <>
                {answering.includes(entry.session) && <StatusPill size="sm" tone="busy" label={ANSWERING} />}
                {entry.incomplete && !answering.includes(entry.session) && <StatusPill size="sm" tone="warn" label={INCOMPLETE} title={INCOMPLETE_DETAIL} />}
              </>
            }
            meta={<><span>{entry.model}</span><span>· {turnsText(entry.turns)} ·</span><When at={entry.updated_at * MS_PER_SECOND} /></>}
            onOpen={() => setOpen(entry.session)}
            wholeCard
            data-testid="computer-session-row"
            data-session={entry.session}
          />
        ))}
      </ul>
      {more && <Button size="sm" variant="outline" className={`self-start ${TALL}`} onClick={older} data-testid="computer-sessions-older">{OLDER_SESSIONS}</Button>}
      {!empty && <p className="text-xs text-muted-foreground">{KEPT_INSIDE_NOTE}</p>}
    </div>
  )
}

function NewSession({ target, access, control, place, close, started }: { target: SessionTarget; access: ModelAccess; control: TurnControl; place: string; close: () => void; started: (session: string, servers: string[]) => void }) {
  const api = useApp((state) => state.computerNodeApi)
  const id = useId()
  const [folder, setFolder] = useState("")
  const [prompt, setPrompt] = useState("")
  const [model, setModel] = useState(() => (access.models[0] ? choiceKey(access.models[0]) : ""))
  const [tools, setTools] = useState<SessionAccess>("read_only")
  const [servers, setServers] = useState<string[]>([])
  const [retention, setRetention] = useState<Retention>(access.retention)
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const directory = folderOf(folder)
  const selection = access.models.find((candidate) => choiceKey(candidate) === model) ?? access.models[0]
  const ready = directory !== null && selection !== undefined && prompt.trim() !== "" && !busy
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    setBusy(true)
    setRefusal(null)
    try {
      const view = await api.start(target, { directory, model: selection.model, account: selection.account, retention, access: tools, servers, prompt })
      control.follow(view, prompt)
      started(view.turn.session, servers)
    } catch (error) {
      setRefusal(computerRefusal(error))
      setBusy(false)
    }
  }
  return (
    <form onSubmit={(event) => void submit(event)} noValidate className="flex flex-col gap-4 rounded-xl border bg-card p-4" data-testid="computer-session-form">
      <div className="flex flex-col gap-0.5">
        <h3 className="font-medium">{NEW_SESSION}</h3>
        <p className="text-xs text-muted-foreground">{place}</p>
      </div>
      <Field id={`${id}-prompt`} label={PROMPT} problem={null}>
        <Textarea id={`${id}-prompt`} value={prompt} disabled={busy} onChange={(event) => setPrompt(event.target.value)} data-testid="computer-session-prompt" />
      </Field>
      <Field id={`${id}-folder`} label={FOLDER} hint={FOLDER_HINT} problem={directory === null ? FOLDER_INVALID : null}>
        <Input id={`${id}-folder`} value={folder} disabled={busy} aria-invalid={directory === null} aria-describedby={`${id}-folder-hint`} onChange={(event) => setFolder(event.target.value)} data-testid="computer-session-folder" />
      </Field>
      <TurnOptions target={target} access={access} model={selection ? choiceKey(selection) : ""} chooseModel={setModel} tools={tools} chooseTools={setTools} servers={servers} chooseServers={setServers} disabled={busy} />
      <RetentionCards value={retention} choose={setRetention} disabled={busy} />
      <Refusal refusal={refusal} data-testid="computer-session-refused" />
      <div className="flex flex-wrap gap-2">
        <Button type="submit" className={TALL} disabled={!ready} aria-busy={busy} data-testid="computer-session-start">
          {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {START_SESSION}
        </Button>
        <Button type="button" variant="outline" className={TALL} disabled={busy} onClick={close}>{CANCEL}</Button>
      </div>
    </form>
  )
}
