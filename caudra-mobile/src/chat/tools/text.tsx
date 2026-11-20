import { Text, View } from "react-native"

import type { OutputOf } from "@/chat/tools/output"
import { TodoRow } from "~/chat/todo-sheet"
import { Entries, type BodyProps } from "~/chat/tools/kit"
import { Markdown } from "~/markdown/markdown"
import { MONO } from "~/markdown/fonts"

export function MarkdownBody({ value }: BodyProps<OutputOf<"Markdown">>) {
  return <Markdown text={value.text} />
}

export function SkillBody({ value }: BodyProps<OutputOf<"Skill">>) {
  return (
    <>
      <Text selectable style={MONO} className="text-xs text-muted-foreground">{value.location}</Text>
      <Markdown text={value.body} />
    </>
  )
}

export function TodoBody({ value }: BodyProps<OutputOf<"TodoList">>) {
  return (
    <View testID="todo-body" className="gap-1">
      <Entries entries={value}>{(todo, index) => <TodoRow key={index} todo={todo} />}</Entries>
    </View>
  )
}
