import { HourglassIcon, LayersIcon } from "lucide-react"

import { BACKGROUND, FOREGROUND, FOREGROUND_TIP } from "@/orchestration/model"

const MODES = {
  background: { icon: LayersIcon, label: BACKGROUND, tip: BACKGROUND },
  foreground: { icon: HourglassIcon, label: FOREGROUND, tip: FOREGROUND_TIP },
} as const

/** Whether a task runs in the background or holds its turn, as an icon that names itself. */
export function ModeMark({ background }: { background: boolean }) {
  const mode = background ? "background" : "foreground"
  const { icon: Icon, label, tip } = MODES[mode]
  return (
    <span className="inline-flex shrink-0 text-muted-foreground" title={tip} data-mode={mode}>
      <Icon aria-hidden className="size-3.5" />
      <span className="sr-only">{label}</span>
    </span>
  )
}
