import { router } from "expo-router"

import { contextPercent, lowestLeft } from "@/provider-accounts/usage"
import { MODEL_OPTION } from "@/acp/wire"
import { useProviderAccounts } from "@/headless/use-provider-accounts"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { useApp, type AppState } from "@/store"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { useVisible } from "~/usage/visible"

const PROVIDER_SEPARATOR = "/"
const PARTS_SEPARATOR = " · "

type Quota = { name: string; left: number }

export const usageLabel = (context: number | null, quota: Quota | null) =>
  `Usage: ${[context !== null && `context ${context}% full`, quota && `${quota.name}, ${quota.left}% left`].filter(Boolean).join(". ")}`

/** The provider of the session's model on this server, whose account quotas the server reads. */
function providerOf(state: AppState, sessionId: string): string | null {
  const session = state.sessions[sessionId]
  const listed = state.known[sessionId]
  if (nodeOf(session ?? listed) !== SELF_NODE) return null
  const option = session?.configOptions.find((entry) => entry.id === MODEL_OPTION)
  const model = option?.type === "select" ? option.currentValue : listed?.model
  return model?.includes(PROVIDER_SEPARATOR) ? model.split(PROVIDER_SEPARATOR, 1)[0]! : null
}

function UsageButton({ sessionId, context, quota }: { sessionId: string; context: number | null; quota: Quota | null }) {
  const shown = [context !== null && `${context}%`, quota && `${quota.left}% left`].filter(Boolean).join(PARTS_SEPARATOR)
  return (
    <IconButton
      testID="usage-chip"
      icon={icons.usage}
      label={usageLabel(context, quota)}
      chipLabel={shown}
      onPress={() => router.push({ pathname: "/usage", params: { session: sessionId } })}
    />
  )
}

function WithQuota({ sessionId, provider, context }: { sessionId: string; provider: string; context: number | null }) {
  const { data, error } = useProviderAccounts(useVisible())
  const group = error ? undefined : data?.providers.find((entry) => entry.provider === provider)
  const left = group ? lowestLeft(group.accounts) : null
  const quota = group && left !== null ? { name: group.name, left } : null
  if (quota === null && context === null) return null
  return <UsageButton sessionId={sessionId} context={context} quota={quota} />
}

/** How full the session's context is and the lowest quota left on its provider's accounts, opening Usage. */
export function UsageChip({ sessionId }: { sessionId: string }) {
  const provider = useApp((state) => providerOf(state, sessionId))
  const usage = useApp((state) => state.sessions[sessionId]?.usage ?? null)
  const context = usage === null ? null : contextPercent(usage)
  if (provider !== null) return <WithQuota sessionId={sessionId} provider={provider} context={context} />
  return context === null ? null : <UsageButton sessionId={sessionId} context={context} quota={null} />
}
