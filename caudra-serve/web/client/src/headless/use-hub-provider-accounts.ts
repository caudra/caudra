import { useCallback, useEffect, useRef, useState } from "react"

import { canSetLendOnly, NOT_SAVED_HERE } from "@/provider-accounts/pool"
import type { HubSide } from "@/headless/use-hub-assignments"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { ModelClass, ModelsReply } from "@/models/api"
import { noticeOf, type Assignment, type EndpointAssignment, type FleetHubEndpoint, type HubProviderAccountsClient, type HubProviderAccountsReply, type HubModelsReply, type ListedHubProviderAccount, type ListedHubEndpoint, type Login, type LoginAnswer, type LoginChoice, type LoginMethod, type NewProvider, type StoredAccount } from "@/hub-provider-accounts/api"
import { useApp } from "@/store"

const STALE_STATUS = 412
const NOT_FOUND_STATUS = 404
/** A machine too old to know which account a login names cannot read the request. */
const UNREAD_STATUS = 400
const UNKNOWN_NODE_KIND = "unknown_node"
const LOGIN_POLL_MS = 2_000
const READING_POLL_MS = 1_000
const WAITING: readonly Login["state"][] = ["pending", "in_progress"]
export const STALE_ASSIGNMENT = "The hub's accounts for this node changed since this page read them, so nothing was saved. Reload them and choose again."
export const ASSIGNMENT_SAVED = "Saved. The node uses the accounts checked here from now on."
export const STALE_MODELS_ASSIGNMENT = "The hub's models for this node changed since this page read them, so nothing was saved. Reload them and choose again."
export const MODELS_ASSIGNMENT_SAVED = "Saved. The node can use the models checked here from now on."
export const KEY_NOT_SAVED = "The provider was added, but its key was not saved. Sign in to it with the key."
export const UPDATE_TO_SIGN_IN = "Update Caudra on this machine to sign in again from here."
export const NO_SUBSCRIPTION_LOGIN = "This provider offers no subscription sign-in from the browser."

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error))
const unpaired = (error: unknown) => error instanceof Refused && error.status === NOT_FOUND_STATUS && (error.details as { kind?: unknown } | undefined)?.kind === UNKNOWN_NODE_KIND
type Assignable = Pick<ListedHubProviderAccount, "provider" | "provider_account" | "kind">
const assignmentOf = ({ provider, provider_account, kind }: Assignable): Assignment => (kind === "keyless" ? { provider, provider_account, keyless: true } : { provider, provider_account })
const keyOf = (providerAccount: Assignable) => `${providerAccount.kind === "keyless" ? "keyless" : "provider-account"}:${providerAccount.provider}/${providerAccount.provider_account}`

/** Every account the hub stores, the nodes that may use each, and what each node and the hub itself last read of
 * its quota. `refresh` asks the hub to read its subscriptions and its nodes to read theirs, and runs once per mount,
 * once under StrictMode too. The list is read again while the hub says it reads or waits for a node's report, and the
 * last list read stays meanwhile. A failed read of the list stops
 * that until the next `refresh`, and `refreshFailure` is what `refresh` itself last failed with, which no later read
 * of the list clears. */
export function useFleetHubProviderAccounts(pollMs = READING_POLL_MS) {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const fleet = useApp(state => state.quotaFleet)
  const reply = useApp(state => state.quotaHub?.value ?? null)
  const [failure, setFailure] = useState<string | null>(null)
  const [refreshFailure, setRefreshFailure] = useState<string | null>(null)
  const [asking, setAsking] = useState(false)
  const [generation, setGeneration] = useState(0)
  useEffect(() => {
    const cancel = new AbortController()
    fleet(cancel.signal, generation > 0).then(
      () => { if (!cancel.signal.aborted) setFailure(null) },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(messageOf(error)) },
    )
    return () => cancel.abort()
  }, [fleet, generation])
  const reload = useCallback(() => setGeneration((current) => current + 1), [])
  const polling = reply !== null && failure === null && (reply.refreshing || reply.provider_accounts.some((providerAccount) => providerAccount.hub_reading?.reading))
  useEffect(() => {
    if (!polling) return
    const timer = setTimeout(reload, pollMs)
    return () => clearTimeout(timer)
  }, [polling, reply, reload, pollMs])
  const refresh = useCallback(async () => {
    setAsking(true)
    setRefreshFailure(null)
    try {
      await client.refreshFleet()
    } catch (error) {
      setRefreshFailure(messageOf(error))
    } finally {
      setAsking(false)
      reload()
    }
  }, [client, reload])
  useEffect(() => {
    let mounted = true
    void Promise.resolve().then(() => { if (mounted) void refresh() })
    return () => { mounted = false }
  }, [refresh])
  return { providerAccounts: reply?.provider_accounts ?? null, failure, refreshFailure, reload, refresh, busy: asking || polling }
}

/** Whether the hub's own sessions use each of its accounts, as its own Accounts list says. `hubSide` sets that against
 * the revision the list was read at, and `onChanged` hears each change. It answers nothing for an account the list
 * does not hold, or before the list is read. `reload` reads the list again, and `failure` is why the last read
 * failed, while the list read before it stays. */
export function useHubOwnProviderAccounts(onChanged: () => void) {
  const list = useApp(state => state.quotaList)
  const writer = useApp((state) => state.providerAccountsWriter)
  const own = useApp(state => state.quotaNodes[SELF_NODE]?.value ?? null)
  const [failure, setFailure] = useState<string | null>(null)
  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      await list(SELF_NODE, signal, !signal)
      if (signal?.aborted) return
      setFailure(null)
    } catch (error) {
      if (!signal?.aborted) setFailure(messageOf(error))
    }
  }, [list])
  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal)
    return () => cancel.abort()
  }, [load])
  const reload = useCallback(() => void load(), [load])
  const reread = async () => {
    await load()
    onChanged()
  }
  const hubSide = (provider: string, name: string): HubSide | undefined => {
    const providerAccount = own?.providers.find((listed) => listed.provider === provider)?.accounts.find((listed) => listed.name === name && listed.hub_provider_account === undefined)
    if (failure !== null || own === null || providerAccount === undefined) return undefined
    const { revision } = own
    const saved = canSetLendOnly(providerAccount)
    return {
      on: providerAccount.lend_only !== true,
      changeable: revision !== undefined && saved,
      fixed: saved ? undefined : NOT_SAVED_HERE,
      set: async (on) => {
        if (revision === undefined) return { outcome: "stale" }
        try {
          await writer.change(SELF_NODE, provider, revision, { lend_only: { [name]: !on } })
          return { outcome: "done" }
        } catch (error) {
          return error instanceof Refused && error.status === STALE_STATUS ? { outcome: "stale" } : { outcome: "refused", reason: messageOf(error) }
        } finally {
          void reread()
        }
      },
      reread,
    }
  }
  return { own: failure === null ? own : null, hubSide, failure, reload }
}

/** Whether the hub's own sessions use each decision and embedding model it defines, as its own Models tab says: a
 * class uses at most one model at a time. `hubSide` turns one on, which replaces the class's model, or off, which
 * leaves the class off, against the revision the models were read at, and `onChanged` hears each change. It answers
 * nothing for a model the hub does not define itself, or before its models are read. */
export function useHubOwnModels(onChanged: () => void) {
  const client = useApp((state) => state.modelsClient)
  const [own, setOwn] = useState<ModelsReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const read = await client.read(SELF_NODE, signal)
      if (signal?.aborted) return
      setOwn(read)
      setFailure(null)
    } catch (error) {
      if (!signal?.aborted) setFailure(messageOf(error))
    }
  }, [client])
  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal)
    return () => cancel.abort()
  }, [load])
  const reread = async () => {
    await load()
    onChanged()
  }
  const hubSide = (kind: ModelClass, name: string): (HubSide & { current: string | null }) | undefined => {
    const models = own?.[kind]
    if (failure !== null || own === null || models === undefined || !models.endpoints.some((endpoint) => endpoint.name === name && endpoint.source === "own")) return undefined
    const current = models.active !== null && (models.active_source ?? "own") === "own" ? models.active : null
    const { revision } = own
    return {
      on: current === name,
      current,
      changeable: true,
      set: async (on) => {
        try {
          await client.activate(SELF_NODE, revision, kind, on ? { name, source: "own" } : null)
          return { outcome: "done" }
        } catch (error) {
          return error instanceof Refused && error.status === STALE_STATUS ? { outcome: "stale" } : { outcome: "refused", reason: messageOf(error) }
        } finally {
          void reread()
        }
      },
      reread,
    }
  }
  return { hubSide, failure }
}

/** Every decision and embedding endpoint the hub defines, whether it may leave the hub, and the nodes it is lent to.
 * `reload` reads the list again. */
export function useFleetHubModels() {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const [endpoints, setEndpoints] = useState<FleetHubEndpoint[] | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [generation, setGeneration] = useState(0)
  useEffect(() => {
    const cancel = new AbortController()
    client.fleetModels(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) { setEndpoints(read); setFailure(null) } },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(messageOf(error)) },
    )
    return () => cancel.abort()
  }, [client, generation])
  const reload = useCallback(() => setGeneration((current) => current + 1), [])
  return { endpoints, failure, reload }
}

/** `unpaired` when the hub has no pairing with the node, which then can borrow none of its accounts. */
export type AssignmentView<Reply> = { state: "loading" } | { state: "unpaired" } | { state: "failed"; message: string } | { state: "ready"; reply: Reply }

/** What the hub lends a node, by kind: how its list is read and replaced, and what is sent for each item checked,
 * `withKey` once the user chose to lend the key of an item given without it. */
interface Lending<Reply extends { revision: string }, Item extends { assigned: boolean }, Sent> {
  read: (client: HubProviderAccountsClient, node: NodeId, signal: AbortSignal) => Promise<Reply>
  write: (client: HubProviderAccountsClient, node: NodeId, revision: string, assigned: Sent[]) => Promise<Reply>
  items: (reply: Reply) => readonly Item[]
  keyOf: (item: Item) => string
  sentOf: (item: Item, withKey: boolean) => Sent
  saved: string
  stale: string
}

const PROVIDER_ACCOUNTS: Lending<HubProviderAccountsReply, ListedHubProviderAccount, Assignment> = {
  read: (client, node, signal) => client.read(node, signal),
  write: (client, node, revision, assigned) => client.write(node, revision, assigned),
  items: (reply) => reply.provider_accounts,
  keyOf,
  sentOf: (providerAccount) => assignmentOf(providerAccount),
  saved: ASSIGNMENT_SAVED,
  stale: STALE_ASSIGNMENT,
}

const MODELS: Lending<HubModelsReply, ListedHubEndpoint, EndpointAssignment> = {
  read: (client, node, signal) => client.readModels(node, signal),
  write: (client, node, revision, assigned) => client.writeModels(node, revision, assigned),
  items: (reply) => reply.endpoints,
  keyOf: (endpoint) => `${endpoint.class}/${endpoint.name}`,
  sentOf: (endpoint, withKey) => {
    const keyless = endpoint.assigned && !withKey ? endpoint.assigned_keyless === true : !endpoint.keyed
    return keyless ? { class: endpoint.class, name: endpoint.name, keyless: true } : { class: endpoint.class, name: endpoint.name }
  },
  saved: MODELS_ASSIGNMENT_SAVED,
  stale: STALE_MODELS_ASSIGNMENT,
}

/** Which of the hub's accounts `node` may use. A save replaces the list against the revision the page read. */
export const useNodeHubProviderAccounts = (node: NodeId) => useLending(node, PROVIDER_ACCOUNTS)

/** Which of the hub's decision and embedding endpoints `node` may use, saved as the accounts are. `onSaved` hears the
 * reply to each save. */
export const useNodeHubModels = (node: NodeId, onSaved?: (reply: HubModelsReply) => void) => useLending(node, MODELS, onSaved)

function useLending<Reply extends { revision: string }, Item extends { assigned: boolean }, Sent>(node: NodeId, lending: Lending<Reply, Item, Sent>, onSaved?: (reply: Reply) => void) {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const [view, setView] = useState<AssignmentView<Reply>>({ state: "loading" })
  const [edited, setEdited] = useState<ReadonlySet<string> | null>(null)
  const [withKey, setWithKey] = useState<ReadonlySet<string>>(new Set())
  const [failure, setFailure] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [generation, setGeneration] = useState(0)
  const { keyOf: keyOfItem } = lending

  useEffect(() => {
    const cancel = new AbortController()
    setView({ state: "loading" })
    lending.read(client, node, cancel.signal).then(
      (reply) => { if (!cancel.signal.aborted) setView({ state: "ready", reply }) },
      (error: unknown) => { if (!cancel.signal.aborted) setView(unpaired(error) ? { state: "unpaired" } : { state: "failed", message: messageOf(error) }) },
    )
    return () => cancel.abort()
  }, [client, node, generation, lending])

  const reload = useCallback(() => {
    setEdited(null)
    setWithKey(new Set())
    setFailure(null)
    setNotice(null)
    setGeneration((current) => current + 1)
  }, [])

  const items = view.state === "ready" ? lending.items(view.reply) : []
  const chosen = edited ?? new Set(items.filter((item) => item.assigned).map(keyOfItem))

  const toggle = (item: Item, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(keyOfItem(item))
    else next.delete(keyOfItem(item))
    setEdited(next)
    setNotice(null)
  }

  const lendKey = (item: Item) => {
    setWithKey(new Set(withKey).add(keyOfItem(item)))
    setEdited(chosen)
    setNotice(null)
  }

  const save = async () => {
    if (view.state !== "ready" || edited === null) return
    setSaving(true)
    setFailure(null)
    try {
      const assigned = items.filter((item) => edited.has(keyOfItem(item))).map((item) => lending.sentOf(item, withKey.has(keyOfItem(item))))
      const reply = await lending.write(client, node, view.reply.revision, assigned)
      setView({ state: "ready", reply })
      setEdited(null)
      setWithKey(new Set())
      setNotice(lending.saved)
      onSaved?.(reply)
    } catch (error) {
      setFailure(error instanceof Refused && error.status === STALE_STATUS ? lending.stale : messageOf(error))
    } finally {
      setSaving(false)
    }
  }

  const changed = edited === null ? 0 : items.filter((item) => edited.has(keyOfItem(item)) !== item.assigned || (item.assigned && edited.has(keyOfItem(item)) && withKey.has(keyOfItem(item)))).length

  return { view, chosen: (item: Item) => chosen.has(keyOfItem(item)), keyChosen: (item: Item) => withKey.has(keyOfItem(item)), changed, failure, notice, saving, toggle, lendKey, save, reload }
}

export type LendingForm = Pick<ReturnType<typeof useNodeHubProviderAccounts>, "changed" | "failure" | "notice" | "saving" | "save" | "reload">

/** Every provider the hub may sign in to, read while `open`, null until read. */
export function useLoginChoices(open: boolean) {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const [choices, setChoices] = useState<LoginChoice[] | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  useEffect(() => {
    if (!open) return
    const cancel = new AbortController()
    client.choices(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) { setChoices(read); setFailure(null) } },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(messageOf(error)) },
    )
    return () => cancel.abort()
  }, [client, open])
  return { choices, failure }
}

/** Where a login from the page stands. `host` asks for the GitHub Enterprise host before the login begins, and `method`
 * asks which way to sign in to a saved account again when its provider offers several. */
export type LoginStep =
  | { step: "choosing" }
  | { step: "method"; choice: LoginChoice; methods: LoginMethod[] }
  | { step: "host"; provider: string; method: LoginMethod }
  | { step: "starting" }
  | { step: "notice"; notice: string; provider: string; method: LoginMethod; host?: string }
  | { step: "login"; login: Login }
  | { step: "refused"; message: string }

const CHOOSING: LoginStep = { step: "choosing" }
const STARTING: LoginStep = { step: "starting" }

/** A login on the hub's own machine, which saves the account to the hub's vault, or one that signs in to `renewed`
 * again on the machine that stores it. A device code login is read until it ends; a paste or key login ends with the
 * answer. `providerName` names the provider of `renewed` once read. `close` cancels a login still waiting, as leaving the page does, and `restart` begins again. */
export function useHubLogin(renewed?: StoredAccount, pollMs = LOGIN_POLL_MS) {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const [shown, setShown] = useState<LoginStep>(renewed ? STARTING : CHOOSING)
  const [answering, setAnswering] = useState(false)
  const waiting = useRef<string | null>(null)
  /** Counts the logins begun or closed, so an answer to an earlier one is dropped. */
  const attempt = useRef(0)
  const node = renewed?.node
  const [providerName, setProviderName] = useState<string>()

  const show = useCallback((next: LoginStep) => {
    waiting.current = next.step === "login" && WAITING.includes(next.login.state) ? next.login.id : null
    setShown(next)
  }, [])

  const begin = async (provider: string, method: LoginMethod, noticeAccepted = false, host?: string) => {
    const mine = ++attempt.current
    show(STARTING)
    try {
      const login = await client.begin(provider, method, noticeAccepted, { host, node, account: renewed?.account })
      if (mine === attempt.current) show({ step: "login", login })
      else void client.cancel(login.id, node).catch(() => undefined)
    } catch (error) {
      if (mine !== attempt.current) return
      const notice = noticeOf(error)
      if (notice !== null) show({ step: "notice", notice, provider, method, host })
      else show({ step: "refused", message: renewed && error instanceof Refused && error.status === UNREAD_STATUS ? UPDATE_TO_SIGN_IN : messageOf(error) })
    }
  }

  const choose = (choice: LoginChoice, method: LoginMethod) => {
    if (choice.needs_host) show({ step: "host", provider: choice.provider, method })
    else void begin(choice.provider, method)
  }

  /** Begins the one subscription login the saved account's provider offers, or asks which of several. */
  const renew = async (account: StoredAccount) => {
    const mine = ++attempt.current
    show(STARTING)
    try {
      const choice = (await client.choices(undefined, account.node)).find((offered) => offered.provider === account.provider)
      if (mine !== attempt.current) return
      setProviderName(choice?.name)
      const methods = choice?.methods.filter((method) => method !== "api_key") ?? []
      if (choice === undefined || methods.length === 0) show({ step: "refused", message: NO_SUBSCRIPTION_LOGIN })
      else if (methods.length > 1) show({ step: "method", choice, methods })
      else choose(choice, methods[0]!)
    } catch (error) {
      if (mine === attempt.current) show({ step: "refused", message: messageOf(error) })
    }
  }

  const answer = async (given: LoginAnswer) => {
    if (shown.step !== "login") return
    setAnswering(true)
    try {
      show({ step: "login", login: await client.finish(shown.login.id, given, node) })
    } catch (error) {
      show({ step: "refused", message: messageOf(error) })
    } finally {
      setAnswering(false)
    }
  }

  const cancel = useCallback(() => {
    attempt.current++
    const id = waiting.current
    waiting.current = null
    if (id !== null) void client.cancel(id, node).catch(() => undefined)
  }, [client, node])

  const close = () => {
    cancel()
    show(renewed ? STARTING : CHOOSING)
  }

  const restart = () => {
    close()
    if (renewed) void renew(renewed)
  }

  const polled = shown.step === "login" && shown.login.challenge.kind === "device_code" && WAITING.includes(shown.login.state) ? shown.login.id : null
  useEffect(() => {
    if (polled === null) return
    let stopped = false
    const timer = setTimeout(() => {
      client.login(polled, node).then(
        (login) => { if (!stopped) show({ step: "login", login }) },
        (error: unknown) => { if (!stopped) show({ step: "refused", message: messageOf(error) }) },
      )
    }, pollMs)
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [client, node, polled, pollMs, shown, show])

  useEffect(() => cancel, [cancel])

  return { shown, providerName, answering, begin, choose, answer, restart, close }
}

/** Adds a custom provider to the hub, then stores `key` for it as an ordinary account when one is given. `add`
 * answers the provider's slug once both are done, and null when either failed, with `failure` saying why. */
export function useAddProvider() {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const [saving, setSaving] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const add = async (provider: Omit<NewProvider, "keyed">, key: string): Promise<string | null> => {
    setSaving(true)
    setFailure(null)
    try {
      const slug = await client.addProvider({ ...provider, keyed: key !== "" })
      if (key === "") return slug
      const login = await client.begin(slug, "api_key", false)
      const finished = await client.finish(login.id, { api_key: key })
      if (finished.state === "done") return slug
      setFailure(finished.problem?.error ?? KEY_NOT_SAVED)
      return null
    } catch (error) {
      setFailure(messageOf(error))
      return null
    } finally {
      setSaving(false)
    }
  }
  return { add, saving, failure }
}
