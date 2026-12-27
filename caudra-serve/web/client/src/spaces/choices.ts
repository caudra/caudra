import { modelsOf } from "@/chat/machine/selectors"
import type { Connection } from "@/integrations/schema"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { isWholeReference } from "@/providers/form"
import type { SpaceChoices } from "@/spaces/api"
import type { Part } from "@/spaces/model"
import type { AppState } from "@/store"

const NO_MODELS = "The models could not be loaded."
const NO_CONNECTIONS = "The connections could not be loaded."
/** The prompt profile Caudra comes with, which its library does not list. */
const BUILTIN_PROFILE = "builtin"

/** Names to choose from, under a heading unless that is empty. */
export type ChoiceGroup = SpaceChoices["tools"][number] & { labels?: Record<string, string> }

const ungrouped = (names: string[]): ChoiceGroup[] => [{ group: "", names: [...new Set(names)] }]

/** The names of `items` under the headings `headed` gives them, both in the order they come. */
function grouped<T>(items: T[], headed: (item: T) => string, named: (item: T) => string, label?: (item: T) => string): ChoiceGroup[] {
  const groups = new Map<string, ChoiceGroup>()
  for (const item of items) {
    const group = headed(item)
    const choices: ChoiceGroup = groups.get(group) ?? { group, names: [] }
    const id = named(item)
    choices.names.push(id)
    const text = label?.(item)
    if (text) (choices.labels ??= {})[id] = text
    groups.set(group, choices)
  }
  return [...groups.values()]
}

const connectionLabel = ({ host, account }: Connection) => (account === null ? host : `${account.login} on ${host}`)

async function integrationsOf(read: () => AppState) {
  await read().refreshIntegrations()
  const { integrations, integrationsError } = read()
  if (integrations === null) throw integrationsError ?? new Error(NO_CONNECTIONS)
  return integrations
}

/** The repositories of every connection that lists any, but for those that could not be read. */
async function repositories(read: () => AppState): Promise<ChoiceGroup[]> {
  const { connections, integrations } = await integrationsOf(read)
  const listing = connections.filter(({ integration }) => integrations.find(({ id }) => id === integration)?.capabilities.repositories)
  const lists = await Promise.allSettled(listing.map(async (connection) => {
    const { items } = await read().integrationsClient.repositories(connection.id, { query: "" })
    return { group: connectionLabel(connection), names: items.map(({ path }) => path) }
  }))
  if (lists.length > 0 && lists.every(({ status }) => status === "rejected")) throw new Error(NO_CONNECTIONS)
  return lists.flatMap((list) => (list.status === "fulfilled" ? list.value : []))
}

/** What the limit `part` can name, spelled as the limits spell it. Empty for a part whose names can only be typed. */
export async function choicesFor(part: Part, read: () => AppState, node: NodeId = SELF_NODE): Promise<ChoiceGroup[]> {
  const state = read()
  switch (part) {
    case "tools":
    case "blocked":
      return (await state.spacesClient.choices()).tools
    case "effort":
      return ungrouped((await state.spacesClient.choices()).efforts)
    case "mcp_servers": {
      const { servers, projects } = await state.mcpClient.read(SELF_NODE)
      return ungrouped([...servers, ...projects.flatMap((project) => project.servers)].map(({ name }) => name))
    }
    case "skills":
    case "profiles": {
      const { own, hub, builtin } = (await state.libraryClient.read(node))[part]
      const always = part === "profiles" ? [BUILTIN_PROFILE] : []
      const entries = [...own, ...hub]
      const groups = ungrouped([...always, ...entries.map(({ name }) => name), ...builtin])
      const descriptions = entries.flatMap(({ name, description }) => description ? [[name, description]] : [])
      if (descriptions.length) groups[0]!.labels = Object.fromEntries(descriptions)
      return groups
    }
    case "connections":
      return ungrouped((await integrationsOf(read)).connections.map((connection) => `${connection.integration}:${connectionLabel(connection)}`))
    case "repositories":
      return repositories(read)
    case "models.chat": {
      if (modelsOf(state, { node }) === null) await state.refreshModels({ node })
      const modelCatalog = modelsOf(read(), { node })
      if (modelCatalog === null) throw new Error(NO_MODELS)
      return grouped(modelCatalog.models, ({ provider, providerName = provider }) => providerName, ({ id }) => id, ({ name }) => name)
    }
    case "models.decisions":
    case "models.embeddings": {
      const { decisions, embeddings } = await state.modelsClient.read(SELF_NODE)
      const { endpoints } = part === "models.decisions" ? decisions : embeddings
      return ungrouped(endpoints.filter(({ model }) => !isWholeReference(model)).map(({ name, model }) => `${name}/${model}`))
    }
    case "provider_accounts": {
      const { provider_accounts } = await state.hubProviderAccountsClient.fleet()
      return grouped(provider_accounts, ({ provider_name }) => provider_name, ({ provider, provider_account }) => `${provider}:${provider_account}`)
    }
    case "models.images": {
      const { choices } = await state.modelsClient.readImages(SELF_NODE)
      return grouped(choices, ({ backend }) => backend, ({ model }) => model, ({ label }) => label)
    }
    case "websites":
    case "budget":
      return []
  }
}
