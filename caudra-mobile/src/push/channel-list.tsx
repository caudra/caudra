import { View } from "react-native"

import { DISTRIBUTOR_REQUIRED } from "~/push/registration"
import { ChoiceRow } from "~/ui/choice-row"
import { Notice } from "~/ui/notice"
import type { PushChannel } from "../../modules/push"

const GOOGLE_DETAIL = "Through Google Play services"
const DISTRIBUTOR_DETAIL = "UnifiedPush distributor"

/** A stable id for tests: Google's id is the app's own package, which differs per build variant. */
export function channelTestID(channel: PushChannel): string {
  return `push-channel-${channel.kind === "google" ? "google" : channel.id}`
}

export function ChannelList({ channels, disabled, onChoose }: { channels: readonly PushChannel[]; disabled?: boolean; onChoose: (id: string) => void }) {
  if (channels.length === 0) return <Notice testID="push-no-channel" tone="warning" text={DISTRIBUTOR_REQUIRED} />
  return <View accessibilityRole="radiogroup">
    {channels.map((channel) => <ChoiceRow key={channel.id} testID={channelTestID(channel)} label={channel.name}
      detail={channel.kind === "google" ? GOOGLE_DETAIL : DISTRIBUTOR_DETAIL} selected={channel.saved} disabled={disabled}
      onPress={() => onChoose(channel.id)} />)}
  </View>
}
