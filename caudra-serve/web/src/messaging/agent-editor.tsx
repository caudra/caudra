import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import { ChevronDownIcon, XIcon } from "lucide-react"

import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { AgentCommand, type AgentAction } from "#web/messaging/agent-command"
import { readWhole, sayAgentName, sayChoice, sayFolder, sayTopic, topicWords } from "#web/messaging/agent-entry"
import { useMailRequest, type MessagingProps } from "#web/messaging/model"
import { money, readDollars, type Amount } from "#web/spaces/budget-entry"
import { blockersOf, useLists } from "#web/spaces/entries"
import { EntryField, FieldSaid, type Entry, type Lists, type Said } from "#web/spaces/entry-field"
import { useHeld, useNewHome } from "#web/spaces/page-scope"
import { Option } from "#web/spaces/parts"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE } from "@/lib/node"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { bareMemberships, splitName } from "@/spaces/names"
import { blockedBy, CANCEL, MODE_NAMES, spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"
import type { AgentDefinition, AgentView } from "@/store/messaging"

export type { AgentAction }

const NEW_AGENT = "New agent"
const CREATE_AGENT = "Create agent"
const SAVE = "Save"
const SAVING = "Saving…"
const ABOUT_NEW = "It starts work when a message comes in, which can cost money."
const ABOUT_EDIT = "Changes count from its next run. A conversation that is open keeps its model."
const CHANGED = "This agent changed. Close this and look at its settings again."
const PROJECTS = "Projects"
const NO_TOPICS = "No topics yet."
const RUNS_AND_BUDGET = "Runs and budget"
const START_BY_ITSELF = "Start by itself"
const START_BY_ITSELF_DETAIL = "A message that gets through starts a run. While this is off, messages wait until you open the agent."
const ABOUT_CHAINS = "A chain is one message and all the work it starts, also in other agents. A handover is one agent writing to the next. Leave a field empty for no limit."
const NO_PROFILE = "None. It starts with the prompt that comes with Caudra."
const BUILTIN = { builtin: "The prompt that comes with Caudra." }
const DEFAULTS = { atOnce: "1", perHour: "60", handovers: "8" }
const MOST_HANDOVERS = 64
const TARGET = "pointer-coarse:min-h-11"

const NEW_MESSAGES: Record<string, { label: string; hint: string }> = {
  hold: { label: "Hold for review", hint: "You see each message first and decide if it starts a run." },
  auto: { label: "Accept from my agents", hint: "Your sessions and agents get through. Scripts and webhooks wait for you unless an automatic check lets them through." },
  accept: { label: "Accept all", hint: "Every message gets through without you, also from scripts." },
  refuse: { label: "Refuse all", hint: "No message gets through." },
}
const PERMISSION_MODES: Record<string, { label: string; hint: string }> = {
  ask: { label: MODE_NAMES.ask, hint: "It asks you before it uses a tool." },
  auto: { label: MODE_NAMES.auto, hint: "An automatic check approves what is safe. The agent asks you about the rest." },
  yolo: { label: MODE_NAMES.yolo, hint: "It never asks. Only the limits of its space still apply." },
}

/** What an agent does with the messages that come in, as its settings call it. */
export const messagesText = (policy: string) => NEW_MESSAGES[policy]?.label ?? policy

/** The settings of an agent in the words of its form. */
export function AgentFacts({ definition: { cwd, model, profile, inbound_policy, permission_ceiling, enabled, wake, budget } }: { definition: AgentDefinition }) {
  const catalog = useApp((state) => state.modelCatalog)
  const amounts = budget && [
    budget.daily_usd !== undefined && `${money(budget.daily_usd)} a day`,
    budget.chain_usd !== undefined && `${money(budget.chain_usd)} per chain`,
    budget.chain_turns !== undefined && `${budget.chain_turns} turns per chain`,
    `${budget.max_hops} handovers per chain`,
  ]
  return (
    <DetailList testId="agent-facts">
      <DetailRow name="Folder"><span className="wrap-anywhere">{cwd}</span></DetailRow>
      <DetailRow name="Model">{catalog?.models.find(({ id }) => id === model)?.name ?? model ?? "Default"}</DetailRow>
      <DetailRow name="Prompt profile">{profile ?? "None"}</DetailRow>
      <DetailRow name="New messages">{messagesText(inbound_policy)}</DetailRow>
      <DetailRow name="Permission mode">{PERMISSION_MODES[permission_ceiling]?.label ?? permission_ceiling}</DetailRow>
      <DetailRow name="Runs">{enabled ? `${wake.max_concurrent} at once, ${wake.per_hour} an hour` : "Only when you open it"}</DetailRow>
      {amounts && <DetailRow name="Budget">{amounts.filter(Boolean).join(", ")}</DetailRow>}
    </DetailList>
  )
}

/** Which of a few ways an agent goes about something, with what that means below. */
function Way({ label, value, ways, onChange, testId }: { label: string; value: string; ways: Record<string, { label: string; hint: string }>; onChange: (value: string) => void; testId: string }) {
  const id = useId()
  return (
    <Field id={id} label={label} problem={null}>
      <Select value={value} onValueChange={onChange}>
        <SelectTrigger id={id} aria-describedby={`${id}-means`} className={`w-full ${TARGET}`} data-testid={testId}><SelectValue /></SelectTrigger>
        <SelectContent>{Object.entries(ways).map(([way, { label }]) => <SelectItem key={way} value={way} className={TARGET}>{label}</SelectItem>)}</SelectContent>
      </Select>
      <p id={`${id}-means`} className="min-h-12 text-xs text-muted-foreground">{ways[value]?.hint}</p>
    </Field>
  )
}

/** The descriptions of the prompt profiles on this machine, by name. */
function useProfileDescriptions(): Record<string, string> {
  const client = useApp((state) => state.libraryClient)
  const [descriptions, setDescriptions] = useState<Record<string, string>>({})
  useEffect(() => {
    let current = true
    client.read(SELF_NODE).then(({ profiles: { own, hub } }) => {
      if (current) setDescriptions({ ...BUILTIN, ...Object.fromEntries([...own, ...hub].flatMap(({ name, description }) => (description ? [[name, description]] : []))) })
    }, () => {})
    return () => { current = false }
  }, [client])
  return descriptions
}

/** `lists` with `change` made to each entry. */
const eachEntry = (lists: Lists, change: (entry: Entry) => Entry): Lists => (Array.isArray(lists) ? lists.map(({ title, entries }) => ({ title, entries: entries.map(change) })) : lists)

interface Draft {
  name: string
  folder: string
  model: string
  profile: string
  topics: string[]
  topic: string
  messages: string
  mode: string
  enabled: boolean
  atOnce: string
  perHour: string
  daily: string
  chain: string
  turns: string
  handovers: string
}
const NUMBERS = ["atOnce", "perHour", "daily", "chain", "turns", "handovers"] as const
type NumberField = (typeof NUMBERS)[number]
const NUMBER_LABELS: Record<NumberField, string> = {
  atOnce: "Runs at once", perHour: "Runs per hour", daily: "Dollars per day", chain: "Dollars per chain", turns: "Turns per chain", handovers: "Handovers per chain",
}
const written = (value: number | undefined) => String(value ?? "")

const draftOf = (definition: AgentDefinition | undefined): Draft => ({
  name: "",
  folder: definition?.cwd ?? "",
  model: definition?.model ?? "",
  profile: definition?.profile ?? "",
  topics: (definition?.topics ?? []).map((topic) => splitName(topic).name),
  topic: "",
  messages: definition?.inbound_policy ?? "hold",
  mode: definition?.permission_ceiling ?? "ask",
  enabled: definition?.enabled ?? true,
  atOnce: definition ? written(definition.wake.max_concurrent) : DEFAULTS.atOnce,
  perHour: definition ? written(definition.wake.per_hour) : DEFAULTS.perHour,
  daily: written(definition?.budget?.daily_usd),
  chain: written(definition?.budget?.chain_usd),
  turns: written(definition?.budget?.chain_turns),
  handovers: definition?.budget ? written(definition.budget.max_hops) : DEFAULTS.handovers,
})
const required = (read: Amount): Amount => (read.amount === undefined ? { amount: null, said: { text: "Write a whole number, such as 20.", wrong: true } } : read)
const numbersOf = (draft: Draft): Record<NumberField, Amount> => ({
  atOnce: required(readWhole(draft.atOnce)),
  perHour: required(readWhole(draft.perHour)),
  daily: readDollars(draft.daily),
  chain: readDollars(draft.chain),
  turns: readWhole(draft.turns),
  handovers: required(readWhole(draft.handovers, MOST_HANDOVERS)),
})

/** Makes an agent, or changes one. Each field has the things of its space first, and says what its text does. */
function AgentForm({ refresh, close, go, agent }: MessagingProps & { agent?: AgentView; close: () => void }) {
  const id = useId()
  const router = useRouter()
  const request = useMailRequest()
  const returnFocus = useFocusReturn(true)
  /** The last part of the form, which opens below what the dialog shows. */
  const runs = useRef<HTMLDivElement>(null)
  const home = useNewHome()
  const { view, space: shown } = useHeld()
  const projects = useApp((state) => state.projectTree) ?? []
  const items = useApp((state) => state.spaceItems?.items) ?? []
  const agents = useApp((state) => state.messaging.data?.agents) ?? []
  const catalog = useApp((state) => state.modelCatalog)
  const descriptions = useProfileDescriptions()
  const definition = agent?.revision?.definition
  const into = agent ? (agent.space ?? GENERAL) : home.into
  const [draft, setDraft] = useState(() => draftOf(definition))
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const set = (change: Partial<Draft>) => setDraft({ ...draft, ...change })
  const nameOf = (space: SpaceId) => (view && spaceLabel(view, space)) ?? ""

  const blockedModel = blockersOf(view, into, "models.chat")
  const blockedProfile = blockersOf(view, into, "profiles")
  const allowed = (blocker: (id: string) => string | undefined) => (entry: Entry): Entry => {
    const space = blocker(entry.id)
    return space === undefined ? entry : { ...entry, note: blockedBy(space), off: true }
  }
  const models = eachEntry(useLists("models.chat", into), allowed(blockedModel))
  const profiles = eachEntry(useLists("profiles", into), (entry) => allowed(blockedProfile)({ ...entry, detail: descriptions[entry.id] }))
  const folders: Lists = [{
    title: view ? `${PROJECTS} in ${nameOf(into)}` : PROJECTS,
    entries: projects.filter((project) => !view || (project.spaces ?? [GENERAL]).includes(into)).map(({ name, root }) => ({ id: root, name })),
  }]
  const topics = items.filter(({ kind, home, shared }) => kind === "topic" && (home === into || shared.some(({ space }) => space === into)))
    .sort((a, b) => Number(b.home === into) - Number(a.home === into))
    .map(({ name, home }): Entry => ({ id: name, note: home === into ? undefined : `From ${nameOf(home)}` }))

  const add = (topic: string) => set({ topics: draft.topics.includes(topic) ? draft.topics : [...draft.topics, topic], topic: "" })
  const taken = agents.flatMap(({ alias, agent: known }) => (alias && known.id !== agent?.agent.id ? [alias.alias] : []))
  const name = sayAgentName(draft.name, taken)
  const folder = sayFolder(draft.folder, { projects, into, nameOf: view ? nameOf : null, move: agent ? null : home.move })
  const model = sayChoice(draft.model, {
    lists: models,
    thing: "model",
    none: `The default of this machine, ${catalog?.models.find((known) => known.id === catalog.defaultModel)?.name ?? catalog?.defaultModel ?? ""}.`,
    about: ({ id, name }) => `${name ?? id} from ${catalog?.models.find((known) => known.id === id)?.providerName ?? "a provider of yours"}.`,
    blocker: blockedModel,
  })
  const profile = sayChoice(draft.profile, { lists: profiles, thing: "prompt profile", none: NO_PROFILE, about: ({ detail }) => detail ?? "The prompt it starts with.", blocker: blockedProfile })
  const topic = sayTopic(draft.topic, { topics: draft.topics, known: topics.map((entry) => entry.id), add })
  const numbers = numbersOf(draft)
  const mistaken = NUMBERS.find((field) => numbers[field].said !== null)
  const latest = agent && agents.find((known) => known.agent.id === agent.agent.id)
  const stale = agent !== undefined && latest?.revision?.revision !== agent.revision?.revision
  const ready = [name, folder, model, profile, topic].every((field) => field.ready) && mistaken === undefined && !stale && !busy

  async function save(event: FormEvent) {
    event.preventDefault()
    if (!ready) return
    setBusy(true)
    setFailure(null)
    const amount = (field: NumberField) => numbers[field].amount ?? undefined
    const budget = { daily_usd: amount("daily"), chain_usd: amount("chain"), chain_turns: amount("turns"), max_hops: amount("handovers")! }
    const next: AgentDefinition = {
      ...(definition && bareMemberships(definition)),
      cwd: draft.folder.trim(), model: draft.model.trim() || null, profile: draft.profile.trim() || null, mode: "build",
      inbound_policy: draft.messages, permission_ceiling: draft.mode, enabled: draft.enabled,
      wake: { max_concurrent: amount("atOnce")!, per_hour: amount("perHour")! },
      budget: draft.daily || draft.chain || draft.turns || draft.handovers !== DEFAULTS.handovers ? budget : null,
      topics: draft.topics,
    }
    try {
      const saved = agent
        ? await request<AgentView>(`/api/agents/${encodeURIComponent(agent.agent.id)}`, { revision: agent.revision?.revision, definition: next }, "PATCH")
        : await request<AgentView>("/api/agents", { alias: draft.name.trim().replace(/^@/, "") || null, node: null, space: into, definition: next })
      refresh()
      close()
      if (shown === null || into === shown.id) go({ view: "participants", participant: saved.agent.id, session: undefined })
      else void router.navigate({ to: pageAddress(pageNamed("agents"), into), search: { view: "participants", participant: saved.agent.id } })
    } catch (error) {
      setFailure(errorMessage(error))
      setBusy(false)
    }
  }

  const numberField = (field: NumberField) => (
    <Field key={field} id={`${id}-${field}`} label={NUMBER_LABELS[field]} problem={null}>
      <Input id={`${id}-${field}`} inputMode={field === "daily" || field === "chain" ? "decimal" : "numeric"} autoComplete="off" value={draft[field]} aria-invalid={numbers[field].amount === null} aria-describedby={`${id}-numbers-said`} onChange={(event) => set({ [field]: event.target.value })} className={TARGET} data-testid={`agent-${field}`} />
    </Field>
  )
  const saidOfNumbers: Said = (mistaken && numbers[mistaken].said) ?? { text: ABOUT_CHAINS }
  const budgetWords = numbers.daily.amount ? `${money(numbers.daily.amount)} a day` : "no budget"

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent
        className="max-sm:h-[calc(100dvh-2rem)] sm:top-[5dvh] sm:max-h-[90dvh] sm:max-w-xl sm:translate-y-0"
        onCloseAutoFocus={returnFocus}
        onEscapeKeyDown={(event) => { if (event.target instanceof Element && event.target.closest("[role=combobox][aria-expanded=true]")) event.preventDefault() }}
        data-testid="agent-editor"
      >
        <DialogHeader>
          <DialogTitle>{agent ? `Edit ${agent.alias ? `@${agent.alias.alias}` : agent.agent.id}` : home.title(NEW_AGENT)}</DialogTitle>
          <DialogDescription>{agent ? ABOUT_EDIT : ABOUT_NEW}</DialogDescription>
        </DialogHeader>
        <DialogForm noValidate onSubmit={(event) => void save(event)}>
          <DialogBody className="flex flex-col gap-2 *:shrink-0">
            {!agent && home.field}
            {!agent && (
              <div className="flex flex-col gap-1 text-sm">
                <label htmlFor={`${id}-name`} className="self-start font-medium">Name</label>
                <Input id={`${id}-name`} value={draft.name} autoComplete="off" autoCapitalize="none" spellCheck={false} aria-invalid={name.said.wrong} aria-describedby={`${id}-name-said`} onChange={(event) => set({ name: event.target.value })} className={TARGET} data-testid="agent-name" />
                <FieldSaid id={`${id}-name-said`} said={name.said} change={(text) => set({ name: text })} focus={() => moveKeyboardTo(document.getElementById(`${id}-name`))} testId="agent-name" />
              </div>
            )}
            <EntryField label="Folder" value={draft.folder} onChange={(text) => set({ folder: text })} lists={folders} pick={(entry) => set({ folder: entry.id })} said={folder.said} none="No project here yet. Paste the path of a folder." over testId="agent-folder" />
            <EntryField label="Model" value={draft.model} onChange={(text) => set({ model: text })} lists={models} pick={(entry) => set({ model: entry.id })} said={model.said} placeholder="Default" over testId="agent-model" />
            <EntryField label="Prompt profile" value={draft.profile} onChange={(text) => set({ profile: text })} lists={profiles} pick={(entry) => set({ profile: entry.id })} said={profile.said} placeholder="None" over testId="agent-profile" />
            <EntryField
              label="Topics"
              value={draft.topic}
              onChange={(text) => set({ topic: text })}
              lists={topics.length > 0 ? [{ title: "", entries: topics }] : []}
              ticked={draft.topics}
              pick={({ id: picked }) => (draft.topics.includes(picked) ? set({ topics: draft.topics.filter((known) => known !== picked), topic: "" }) : set({ topic: picked }))}
              said={topic.said}
              none="No topic here yet. Type the name of one."
              over
              testId="agent-topics"
            >
              <Topics topics={draft.topics} remove={(gone) => set({ topics: draft.topics.filter((known) => known !== gone) })} />
            </EntryField>
            <div className="grid gap-3 pt-2 sm:grid-cols-2">
              <Way label="New messages" value={draft.messages} ways={NEW_MESSAGES} onChange={(messages) => set({ messages })} testId="agent-messages" />
              <Way label="Permission mode" value={draft.mode} ways={PERMISSION_MODES} onChange={(mode) => set({ mode })} testId="agent-mode" />
            </div>
            <Collapsible ref={runs} defaultOpen={mistaken !== undefined} onOpenChange={(open) => { if (open) requestAnimationFrame(() => runs.current?.scrollIntoView({ block: "nearest" })) }}>
              <CollapsibleTrigger className="group flex min-h-8 w-full items-center gap-1 rounded-md text-left text-sm font-medium focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="agent-runs">
                <ChevronDownIcon aria-hidden className="size-4 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
                {RUNS_AND_BUDGET}
                <span className="ml-1 min-w-0 truncate text-xs font-normal text-muted-foreground group-data-[state=open]:hidden">{`${draft.atOnce} at once, ${draft.perHour} an hour, ${budgetWords}`}</span>
              </CollapsibleTrigger>
              <CollapsibleContent className="flex flex-col gap-3 pt-2">
                <Option label={START_BY_ITSELF} detail={START_BY_ITSELF_DETAIL} on={draft.enabled} turn={(enabled) => set({ enabled })} testId="agent-enabled" />
                <div className="grid grid-cols-2 gap-3">{NUMBERS.map(numberField)}</div>
                <FieldSaid id={`${id}-numbers-said`} said={saidOfNumbers} change={(text) => { if (mistaken) set({ [mistaken]: text }) }} focus={() => moveKeyboardTo(document.getElementById(`${id}-${mistaken}`))} testId="agent-numbers" />
              </CollapsibleContent>
            </Collapsible>
          </DialogBody>
          {(stale || failure !== null) && <p role="alert" className="text-sm wrap-anywhere text-destructive">{stale ? CHANGED : failure}</p>}
          <DialogFooter>
            <Button type="button" variant="outline" className={TARGET} disabled={busy} onClick={close}>{CANCEL}</Button>
            <Button type="submit" className={TARGET} disabled={!ready} data-testid="agent-save">{busy ? SAVING : agent ? SAVE : CREATE_AGENT}</Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}

/** The topics the agent listens to so far, in a line that is there from the start. */
function Topics({ topics, remove }: { topics: string[]; remove: (topic: string) => void }): ReactNode {
  return (
    <ul aria-label="Topics it listens to" className="flex min-h-7 flex-wrap items-center gap-1.5 text-xs pointer-coarse:min-h-11" data-testid="agent-topic-list">
      {topics.map((topic) => (
        <li key={topic} className="inline-flex max-w-full items-center rounded-md bg-muted pl-2">
          <span className="min-w-0 truncate">{topicWords(topic)}</span>
          <Button type="button" variant="ghost" size="icon-xs" className="pointer-coarse:size-11" aria-label={`Remove ${topicWords(topic)}`} onClick={() => remove(topic)}><XIcon /></Button>
        </li>
      ))}
      {topics.length === 0 && <li className="text-muted-foreground">{NO_TOPICS}</li>}
    </ul>
  )
}

/** Makes or changes an agent, or asks before one is paused, resumed, retired or given a name. */
export function AgentEditor({ command, ...props }: MessagingProps & { command: AgentAction; close: () => void }) {
  if (command.action === "create") return <AgentForm {...props} />
  return command.action === "edit" ? <AgentForm {...props} agent={command.agent} /> : <AgentCommand {...props} command={command} />
}
