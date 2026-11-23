import { View } from "react-native"

import { BACKGROUND, FOREGROUND_TIP } from "@/orchestration/model"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const LABELS = { background: BACKGROUND, foreground: FOREGROUND_TIP }

/** Whether a task runs in the background or holds its turn, as an icon with its own accessibility label. */
export function ModeMark({ background }: { background: boolean }) {
  const mode = background ? "background" : "foreground"
  return (
    <View testID={`mode-${mode}`} accessible accessibilityRole="image" accessibilityLabel={LABELS[mode]}>
      <Icon icon={icons.mode[mode]} size="sm" className="text-muted-foreground" />
    </View>
  )
}
