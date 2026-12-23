import { useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react"
import { ArrowLeftIcon, BotIcon, ChevronRightIcon, LoaderCircleIcon, SendIcon, SquareIcon, Trash2Icon, UserIcon, WrenchIcon } from "lucide-react"

import { computerRefusal, type ComputerRefusal } from "@/computers/api"
import type { ApprovalAnswer, ModelAccess, SessionAccess, SessionEntry, SessionTarget, TurnAsk } from "@/computers/node-api"
import {
  ALLOW_ONCE, ALLOW_TURN, ANSWERING, APPROVAL, APPROVAL_CUT, ASK_FIRST, ASK_FIRST_DETAIL, BACK_TO_SESSIONS, CAUDRA, choiceKey, CONTINUE, DELETE_COPY, DELETE_COPY_CONFIRM, DELETE_COPY_DETAIL,
  DELETE_COPY_TITLE, DENY, INCOMPLETE, INCOMPLETE_DETAIL, joinTurn, MCP_SERVERS, MCP_SERVERS_DETAIL, MODEL, MORE_MESSAGES, PARTIAL_DETAIL, PROMPT, READ_ONLY, READ_ONLY_COPY, READ_ONLY_DETAIL, REASONING, STOP_TURN, SUMMARY,
  TOOL_FAILED, TOOLS, transcriptBlocks, turnEndText, YOU, type LiveBlock, type TranscriptBlock,
} from "@/computers/sessions"
import { callText, WORKDIR } from "@/headless/asks"
import { useComputerServers, useTranscript, type TurnControl } from "@/headless/use-computer-node"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { Markdown } from "#web/chat/markdown"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Textarea } from "#web/components/ui/textarea"
import { CANCEL } from "./create-dialog"
import { ChoiceCards, refusalText } from "./template-dialogs"

const TALL = "pointer-coarse:min-h-11"

export function Refusal({ refusal, ...props }: { refusal: ComputerRefusal | null; "data-testid"?: string }) {
  return refusal && <Notice tone="danger" role="alert" {...props}><ServerText message={refusalText(refusal)} /></Notice>
}

/** One session: the hub's copy, the turn it answers now, and a prompt to continue it while the computer is connected.
 * `entry` is null for a session kept only inside the computer, which shows only what this page saw of it. */
export function SessionView({ node, host, id, session, entry, target, access, servers, chooseServers, control, back, place }: {
  node: NodeId
  host: string
  id: string
  session: string
  entry: SessionEntry | null
  target: SessionTarget | null
  access: ModelAccess | null
  servers: readonly string[]
  chooseServers: (servers: string[]) => void
  control: TurnControl
  back: () => void
  place: string
}) {
  const { turn } = control
  const running = turn?.status.state === "running"
  return (
    <section className="flex flex-col gap-3" data-testid="computer-session" data-session={session}>
      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="ghost" className={TALL} onClick={back} data-testid="computer-sessions-back"><ArrowLeftIcon aria-hidden />{BACK_TO_SESSIONS}</Button>
        <h3 className="min-w-0 flex-1 font-medium break-words">{entry?.title || turn?.prompt || session}</h3>
        {running && <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={ANSWERING} />}
        {entry?.incomplete && !running && <StatusPill size="sm" tone="warn" label={INCOMPLETE} title={INCOMPLETE_DETAIL} />}
        {entry && !running && <DeleteCopy host={host} id={id} entry={entry} deleted={back} />}
      </div>
      <p className="text-xs text-muted-foreground" data-testid="computer-session-place">{place}</p>
      {entry ? <StoredTurns node={node} host={host} id={id} entry={entry} control={control} /> : [...control.past, ...(turn ? [turn] : [])].map((shown, index) => <TurnBlocks key={index} {...joinTurn([], shown, false)} running={shown === turn && running} />)}
      <TurnState control={control} />
      {target && access ? (
        <Continue target={target} session={session} model={entry?.model ?? null} access={access} servers={servers} chooseServers={chooseServers} control={control} />
      ) : (
        <Notice tone="info">{READ_ONLY_COPY}</Notice>
      )}
    </section>
  )
}

/** The hub's copy with the turn that runs now after it, until the copy holds that turn too. */
function StoredTurns({ node, host, id, entry, control }: { node: NodeId; host: string; id: string; entry: SessionEntry; control: TurnControl }) {
  const { turn } = control
  const running = turn?.status.state === "running"
  const { page, items, error, more } = useTranscript(node, host, id, entry.enrollment, entry.session, running ? 0 : 1)
  const revision = page?.revision ?? null
  const [began, setBegan] = useState<number | null>(null)
  const ran = useRef<number | null>(null)
  const started = running ? turn.started : null
  useEffect(() => {
    if (started !== null) setBegan((before) => (ran.current === started ? (before ?? revision) : revision))
    ran.current = started
  }, [started, revision])
  const copied = turn !== null && !running && page !== null && !page.incomplete && page.next === null && revision !== began
  const blocks = useMemo(() => transcriptBlocks(items), [items])
  const joined = joinTurn(blocks, turn, copied)
  return (
    <>
      <Refusal refusal={error} />
      {page?.incomplete && !running && <Notice tone="warning" data-testid="computer-session-incomplete">{INCOMPLETE_DETAIL}</Notice>}
      <TurnBlocks {...joined} running={running} />
      {page !== null && page.next !== null && <Button size="sm" variant="outline" className={`self-start ${TALL}`} onClick={more} data-testid="computer-session-more">{MORE_MESSAGES}</Button>}
    </>
  )
}

function TurnBlocks({ blocks, prompt, live, running }: { blocks: TranscriptBlock[]; prompt: string | null; live: LiveBlock[]; running: boolean }) {
  return (
    <div className="flex flex-col gap-3" data-testid="computer-session-messages">
      {blocks.map((block) => <StoredBlock key={block.id} block={block} />)}
      {prompt !== null && <Message icon={<UserIcon aria-hidden className="size-4" />} who={YOU}><p className="whitespace-pre-wrap wrap-anywhere">{prompt}</p></Message>}
      {live.length > 0 && (
        <Message icon={<BotIcon aria-hidden className="size-4" />} who={CAUDRA}>
          <div className="flex flex-col gap-2" aria-busy={running} data-testid="computer-session-live">
            {live.map((block, index) =>
              block.kind === "text" ? (
                <Markdown key={index} text={block.text} streaming={running && index === live.length - 1} />
              ) : block.kind === "note" ? (
                <p key={index} className="text-xs text-muted-foreground">{block.text}</p>
              ) : (
                <p key={block.id} className="flex items-center gap-1.5 text-xs text-muted-foreground" data-testid="computer-session-tool" data-state={block.state}>
                  {block.state === "running" ? <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" /> : <WrenchIcon aria-hidden className="size-3.5" />}
                  <code>{block.name}</code>
                  {block.state === "failed" && <span className="text-destructive">{TOOL_FAILED}</span>}
                </p>
              ),
            )}
          </div>
        </Message>
      )}
    </div>
  )
}

function Message({ icon, who, children }: { icon: ReactNode; who: string; children: ReactNode }) {
  return (
    <article className="flex min-w-0 gap-2 text-sm">
      <span className="mt-0.5 shrink-0 text-muted-foreground">{icon}</span>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <span className="text-xs font-medium text-muted-foreground">{who}</span>
        {children}
      </div>
    </article>
  )
}

function StoredBlock({ block }: { block: TranscriptBlock }) {
  const partial = block.partial && <p className="text-xs text-muted-foreground">{PARTIAL_DETAIL}</p>
  switch (block.kind) {
    case "user":
      return <Message icon={<UserIcon aria-hidden className="size-4" />} who={YOU}><p className="whitespace-pre-wrap wrap-anywhere">{block.text}</p>{partial}</Message>
    case "assistant":
      return <Message icon={<BotIcon aria-hidden className="size-4" />} who={CAUDRA}><Markdown text={block.text} />{partial}</Message>
    case "summary":
    case "reasoning":
      return <Folded title={block.kind === "summary" ? SUMMARY : REASONING}><Markdown text={block.text} />{partial}</Folded>
    case "tool":
      return (
        <Folded title={<><WrenchIcon aria-hidden className="size-3.5" /><code>{block.name}</code>{block.failed && <span className="text-destructive">{TOOL_FAILED}</span>}</>}>
          {block.output !== null && <pre className="max-h-80 overflow-auto rounded-md bg-muted/40 p-2 text-xs whitespace-pre-wrap wrap-anywhere">{block.output}</pre>}
          {partial}
        </Folded>
      )
  }
}

function Folded({ title, children }: { title: ReactNode; children: ReactNode }) {
  return (
    <Collapsible className="ml-6 text-sm">
      <CollapsibleTrigger className={`group flex items-center gap-1.5 text-xs text-muted-foreground hover:text-foreground ${TALL}`}>
        <ChevronRightIcon aria-hidden className="size-3.5 transition-transform group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
        {title}
      </CollapsibleTrigger>
      <CollapsibleContent className="flex flex-col gap-1 pt-1">{children}</CollapsibleContent>
    </Collapsible>
  )
}

/** What the running turn waits for, how the last one ended, and why the page lost sight of it. */
function TurnState({ control }: { control: TurnControl }) {
  const { turn, error, answer } = control
  const ended = turn && turnEndText(turn.status)
  return (
    <>
      {turn?.asks.map((ask) => <Approval key={ask.id} ask={ask} answer={(reply) => answer(ask.id, reply)} />)}
      {ended && <Notice tone={ended.tone} role="status" data-testid="computer-session-ended">{ended.text}</Notice>}
      <Refusal refusal={error} data-testid="computer-session-lost" />
    </>
  )
}

function Approval({ ask, answer }: { ask: TurnAsk; answer: (reply: ApprovalAnswer) => Promise<ComputerRefusal | null> }) {
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const id = useId()
  const call = callText(ask.input, ask.scopes)
  const reply = async (chosen: ApprovalAnswer) => {
    setBusy(true)
    const refused = await answer(chosen)
    setRefusal(refused)
    if (refused) setBusy(false)
  }
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2 rounded-lg border border-primary/40 p-3 text-sm" data-testid="computer-approval" data-tool={ask.tool}>
      <h4 id={id} className="font-medium">{APPROVAL}: <code>{ask.tool}</code></h4>
      {call.command !== null && <CallBlock text={call.command} />}
      {call.workdir !== null && <p className="text-xs text-muted-foreground">{WORKDIR}: <code className="break-all">{call.workdir}</code></p>}
      {call.scopes.length > 0 && <ul className="flex flex-col gap-1">{call.scopes.map((scope) => <li key={scope}><code className="text-xs whitespace-pre-wrap break-all">{scope}</code></li>)}</ul>}
      {call.input !== null && <CallBlock text={call.input} />}
      {ask.cut && <Notice tone="warning">{APPROVAL_CUT}</Notice>}
      <Refusal refusal={refusal} />
      <div className="flex flex-wrap gap-2">
        <Button size="sm" className={TALL} disabled={busy} onClick={() => void reply("allow")} data-testid="computer-approval-allow">{ALLOW_ONCE}</Button>
        <Button size="sm" variant="outline" className={TALL} disabled={busy} onClick={() => void reply("allow_turn")} data-testid="computer-approval-allow-turn">{ALLOW_TURN}</Button>
        <Button size="sm" variant="outline" className={TALL} disabled={busy} onClick={() => void reply("deny")} data-testid="computer-approval-deny">{DENY}</Button>
      </div>
    </section>
  )
}

function CallBlock({ text }: { text: string }) {
  return <pre className="max-h-60 overflow-auto rounded-md bg-muted/40 p-2 text-xs whitespace-pre-wrap wrap-anywhere">{text}</pre>
}

/** The model, what tools may do and the MCP servers, which each turn chooses anew. */
export function TurnOptions({ target, access, model, chooseModel, tools, chooseTools, servers, chooseServers, disabled }: {
  target: SessionTarget
  access: ModelAccess
  model: string
  chooseModel: (key: string) => void
  tools: SessionAccess
  chooseTools: (tools: SessionAccess) => void
  servers: readonly string[]
  chooseServers: (servers: string[]) => void
  disabled: boolean
}) {
  const id = useId()
  return (
    <>
      <div className="flex flex-col gap-1 text-sm">
        <label htmlFor={id} className="font-medium">{MODEL}</label>
        <Select value={model} onValueChange={chooseModel} disabled={disabled}>
          <SelectTrigger id={id} className={TALL} data-testid="computer-session-model"><SelectValue /></SelectTrigger>
          <SelectContent>
            {access.models.map((selection) => (
              <SelectItem key={choiceKey(selection)} value={choiceKey(selection)}>
                {selection.model}
                <span className="ml-auto pl-3 text-xs text-muted-foreground">{selection.account}</span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <ChoiceCards
        label={TOOLS}
        value={tools}
        choose={chooseTools}
        disabled={disabled}
        choices={[{ value: "read_only", label: READ_ONLY, detail: READ_ONLY_DETAIL }, { value: "ask", label: ASK_FIRST, detail: ASK_FIRST_DETAIL }]}
      />
      <ServerChoice target={target} picked={servers} choose={chooseServers} disabled={disabled} />
    </>
  )
}

/** The MCP servers set up in the computer, with a picked one it no longer offers so it can be left out. */
function ServerChoice({ target, picked, choose, disabled }: { target: SessionTarget; picked: readonly string[]; choose: (servers: string[]) => void; disabled: boolean }) {
  const id = useId()
  const offered = useComputerServers(target)
  const names = [...offered, ...picked.filter((name) => !offered.includes(name))]
  if (names.length === 0) return null
  return (
    <div role="group" aria-labelledby={id} aria-describedby={`${id}-detail`} className="flex flex-col gap-1 text-sm" data-testid="computer-session-servers">
      <span id={id} className="font-medium">{MCP_SERVERS}</span>
      <p id={`${id}-detail`} className="text-xs text-muted-foreground">{MCP_SERVERS_DETAIL}</p>
      <div className="flex flex-wrap gap-x-4 gap-y-1">
        {names.map((name) => (
          <label key={name} className={`flex min-h-8 cursor-pointer items-center gap-2 ${TALL}`}>
            <Checkbox
              checked={picked.includes(name)}
              disabled={disabled}
              onCheckedChange={(checked) => choose(checked === true ? [...picked, name] : picked.filter((other) => other !== name))}
              data-testid="computer-session-server"
              data-server={name}
            />
            <span className="break-all">{name}</span>
          </label>
        ))}
      </div>
    </div>
  )
}

function Continue({ target, session, model, access, servers, chooseServers, control }: {
  target: SessionTarget
  session: string
  model: string | null
  access: ModelAccess
  servers: readonly string[]
  chooseServers: (servers: string[]) => void
  control: TurnControl
}) {
  const api = useApp((state) => state.computerNodeApi)
  const preferred = access.models.find((selection) => selection.model === model) ?? access.models[0]
  const [chosen, setChosen] = useState(preferred ? choiceKey(preferred) : "")
  const [tools, setTools] = useState<SessionAccess>("read_only")
  const [prompt, setPrompt] = useState("")
  const [sending, setSending] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const running = control.turn?.status.state === "running"
  const selection = access.models.find((candidate) => choiceKey(candidate) === chosen) ?? preferred
  const send = async (event: FormEvent) => {
    event.preventDefault()
    if (selection === undefined || prompt.trim() === "" || sending || running) return
    setSending(true)
    setRefusal(null)
    try {
      control.follow(await api.resume(target, session, { model: selection.model, account: selection.account, access: tools, servers: [...servers], prompt }), prompt)
      setPrompt("")
    } catch (error) {
      setRefusal(computerRefusal(error))
    }
    setSending(false)
  }
  if (running)
    return (
      <Button size="sm" variant="outline" className={`self-start ${TALL}`} onClick={() => void control.cancel().then(setRefusal)} data-testid="computer-session-stop">
        <SquareIcon aria-hidden />
        {STOP_TURN}
      </Button>
    )
  return (
    <form onSubmit={(event) => void send(event)} className="flex flex-col gap-3 rounded-lg border p-3">
      <Textarea value={prompt} onChange={(event) => setPrompt(event.target.value)} disabled={sending} aria-label={PROMPT} placeholder={PROMPT} data-testid="computer-session-prompt" />
      <TurnOptions target={target} access={access} model={selection ? choiceKey(selection) : ""} chooseModel={setChosen} tools={tools} chooseTools={setTools} servers={servers} chooseServers={chooseServers} disabled={sending} />
      <Refusal refusal={refusal} data-testid="computer-session-refused" />
      <Button type="submit" size="sm" className={`self-start ${TALL}`} disabled={prompt.trim() === "" || sending} aria-busy={sending} data-testid="computer-session-send">
        {sending ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <SendIcon aria-hidden />}
        {CONTINUE}
      </Button>
    </form>
  )
}

function DeleteCopy({ host, id, entry, deleted }: { host: string; id: string; entry: SessionEntry; deleted: () => void }) {
  const api = useApp((state) => state.computerNodeApi)
  const [asking, setAsking] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const remove = async () => {
    try {
      await api.forget(host, id, entry.enrollment, entry.session)
      deleted()
    } catch (error) {
      setRefusal(computerRefusal(error))
    }
  }
  return (
    <>
      <Button size="sm" variant="ghost" className={TALL} onClick={() => { setRefusal(null); setAsking(true) }} data-testid="computer-session-delete"><Trash2Icon aria-hidden />{DELETE_COPY}</Button>
      <Confirm open={asking} close={() => setAsking(false)} title={DELETE_COPY_TITLE} detail={DELETE_COPY_DETAIL} label={DELETE_COPY_CONFIRM} confirm={() => void remove()} testId="computer-session-delete-confirm" />
      <Refusal refusal={refusal} data-testid="computer-session-delete-failed" />
    </>
  )
}

export function Confirm({ open, close, title, detail, label, confirm, testId }: { open: boolean; close: () => void; title: string; detail: string; label: string; confirm: () => void; testId: string }) {
  return (
    <AlertDialog open={open} onOpenChange={(next) => { if (!next) close() }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{detail}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel className={TALL}>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction className={TALL} onClick={confirm} data-testid={testId}>{label}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
