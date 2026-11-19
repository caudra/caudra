import { Stack, useLocalSearchParams } from "expo-router"
import { nodeIdSchema } from "@/lib/node"
import { RECEIPT_LABEL } from "@/receipt/review"
import { ReceiptScreen } from "~/receipt/screen"
import { ServerScreen } from "~/servers/server-screen"

export default function ReceiptRoute() {
  const { node, session } = useLocalSearchParams<{ node: string; session: string }>()
  return <ServerScreen>{connection => <>
    <Stack.Screen options={{ title: RECEIPT_LABEL }} />
    <ReceiptScreen key={`${connection.id}:${node}:${session}`} connection={connection} node={nodeIdSchema.parse(node)} sessionId={session} />
  </>}</ServerScreen>
}
