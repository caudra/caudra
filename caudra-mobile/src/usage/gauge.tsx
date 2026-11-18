import { Pressable, Text, type ColorValue } from "react-native"
import { router } from "expo-router"

import { lowestLeft } from "@/accounts/usage"
import { MODEL_OPTION } from "@/acp/wire"
import { useAccounts } from "@/headless/use-accounts"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { useApp } from "@/store"
import { QuotaBar } from "~/usage/quota-bar"
import { useVisible } from "~/usage/visible"

function ProviderGauge({ provider, session, tint }: { provider: string; session: string; tint?: ColorValue }) {
  const { data, error } = useAccounts(useVisible())
  const group = data?.providers.find(group => group.provider === provider)
  if (!group || error) return null
  const left = lowestLeft(group.accounts)
  if (left === null) return null
  return <Pressable accessibilityRole="button" accessibilityLabel={`Usage: ${group.name}, ${left}% left`} onPress={() => router.push({ pathname: "/usage", params: { session } })} className="min-h-11 min-w-11 justify-center gap-1 px-1">
    <Text className="text-center text-xs tabular-nums" style={{ color: tint }}>{left}%</Text>
    <QuotaBar percent={left} />
  </Pressable>
}

export function UsageGauge({ sessionId, tint }: { sessionId: string; tint?: ColorValue }) {
  const provider = useApp(state => {
    const session = state.sessions[sessionId]
    const listed = state.known[sessionId]
    if (nodeOf(session ?? listed) !== SELF_NODE) return null
    const option = session?.configOptions.find(option => option.id === MODEL_OPTION)
    const model = option?.type === "select" ? option.currentValue : listed?.model
    return model?.includes("/") ? model.split("/", 1)[0] : null
  })
  return provider ? <ProviderGauge provider={provider} session={sessionId} tint={tint} /> : null
}
