import { useMemo } from "react"
import { View } from "react-native"

import { rowRunner } from "@/chat/tools/nested"
import { shownOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { toolBodyText } from "@/chat/tools/text"
import { useItem } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { TextBlock } from "~/chat/tools/kit"
import { drawsOutput, OutputView } from "~/chat/tools/output"

/** A call as text, read whole so what it prints while it runs follows. */
function CallText({ id }: { id: string }) {
  const item = useItem(id)
  return <TextBlock text={item?.type === "tool" ? toolBodyText(item.call) : ""} />
}

/** What an opened call shows: the body the app draws for its output, or for
 * the preview of it while the model writes it, else its text. */
export function ToolBody({ item }: { item: ToolItem }) {
  const { structured, toolName, rawInput } = item.call
  const shown = useMemo(() => shownOf(structured, toolEntry(structured?.card?.family, toolName).drafts), [structured, toolName])
  const runner = useMemo(() => rowRunner(item.id), [item.id])
  return (
    <View className="ml-5 gap-1">
      {shown?.kind === "output" && drawsOutput(shown.output) ? (
        <OutputView output={shown.output} depth={0} runner={runner} input={rawInput} />
      ) : (
        <CallText id={item.key} />
      )}
    </View>
  )
}
