import type { ReactNode } from "react"
import { Text, View } from "react-native"

import { ASSISTANT_LABEL, noteCount, REVIEW_DISPLAY_NAMES, reviewParts } from "@/chat/review"
import { useMessageText } from "@/chat/transcript"
import type { NoticeItem } from "@/chat/types"
import { PROVENANCE_LABELS, type HeaderParts } from "@/chat/tools/model"
import { Markdown } from "~/markdown/markdown"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export function PromptText({ id }: { id: string }) {
  return reviewParts(useMessageText(id)).map((part, index) => part.notes ? (
    <View key={index} testID="review-card" className="gap-2 rounded-md border border-border p-3">
      <Text accessibilityRole="header" className="font-semibold text-foreground">Review · {noteCount(part.notes.length)}</Text>
      {part.notes.map((note, i) => <View key={i} className="gap-1">
        {note.label !== ASSISTANT_LABEL && <Text className="text-xs text-muted-foreground">{REVIEW_DISPLAY_NAMES[note.label]}</Text>}
        <Text selectable className="border-l-2 border-border pl-2 text-sm leading-5 text-muted-foreground">{note.quote}</Text>
        <Text selectable className="text-base leading-6 text-foreground">{note.comment}</Text>
      </View>)}
    </View>
  ) : <Markdown key={index} text={part.text} />)
}

export function NoticeLine({ item, children }: { item: NoticeItem; children: ReactNode }) {
  const tone = item.tone ?? "info"
  const kind = item.observation ? (tone === "info" ? "observation" : tone) : item.ended ?? tone
  return <View className="flex-row items-start gap-2">
    <Icon icon={icons.notice[kind]} testID={`notice-icon-${kind}`} size="sm" className="text-muted-foreground" />
    <View className="min-w-0 flex-1">{children}</View>
  </View>
}

export function HeaderNotes({ parts }: { parts: HeaderParts }) {
  return <>
    {parts.annotation && <Text numberOfLines={2} className="shrink text-xs text-muted-foreground">{parts.annotation}</Text>}
    {parts.chips.map(chip => <Text key={chip} className="rounded bg-muted px-1 text-xs text-muted-foreground">{PROVENANCE_LABELS[chip]}</Text>)}
  </>
}
