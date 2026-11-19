import { useState } from "react"
import { Text } from "react-native"

import type { PermissionOption } from "@agentclientprotocol/sdk"
import { permissionReview, type Answer, type PermissionAsk } from "@/headless/asks"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { icons } from "~/ui/icons"

export function PermissionCard({ ask, answer, asker }: { ask: PermissionAsk; answer: Answer; asker: string }) {
  const [confirm, setConfirm] = useState<{ ask: PermissionAsk; option: PermissionOption } | null>(null)
  const { faithful, title, target, operation } = permissionReview(ask)
  const once = ask.options.find((option) => option.kind === "allow_once")
  const deny = ask.options.find((option) => option.kind === "reject_once")
  const select = (option: PermissionOption) => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })
  const lasting = ask.options.filter((option) => option.kind === "allow_always" || option.kind === "reject_always")
  return (
    <>
      <Text className="text-sm text-muted-foreground">Requested by {asker}</Text>
      <Text className="text-base font-semibold text-foreground">{title}</Text>
      <Text selectable className="text-foreground">{target}</Text>
      <Text selectable className="font-mono text-foreground">{operation}</Text>
      <Text className="text-sm text-muted-foreground">{faithful ? "This decision applies to this call only." : "Review on the computer to allow this call."}</Text>
      <ErrorText text={ask.policyDenied} />
      <Buttons>
        {faithful && once && <SheetButton testID="permission-allow_once" tone="primary" icon={icons.approve} label="Allow once" onPress={() => select(once)} />}
        <SheetButton testID="permission-reject_once" icon={icons.deny} label="Deny" onPress={() => deny ? select(deny) : answer(ask.requestId, { outcome: { outcome: "cancelled" } })} />
      </Buttons>
      {faithful && lasting.length > 0 && <>
        <Text className="text-sm text-muted-foreground">Remember a decision</Text>
        {lasting.map((option) => <SheetButton key={option.optionId} label={option.name} onPress={() => setConfirm({ ask, option })} />)}
        {confirm?.ask === ask && <Buttons>
          <SheetButton label={`Confirm: ${confirm.option.name}`} onPress={() => select(confirm.option)} />
          <SheetButton label="Cancel" onPress={() => setConfirm(null)} />
        </Buttons>}
      </>}
    </>
  )
}
