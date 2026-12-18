import { useMemo, useState } from "react"
import { FlatList, Pressable, ScrollView, Text, TextInput, View } from "react-native"

import {
  NO_REVIEW_NOTES,
  noteCount,
  REVIEW_DISPLAY_NAMES,
  REVIEW_PASSAGES,
  selectedPassage,
  SEND_REVIEW,
  sourceLines,
  trimReviewText,
  type ReviewNote,
  type ReviewSource,
} from "@/chat/review"
import { CANCEL_LABEL } from "@/controls/model"
import { randomId } from "@/lib/random-id"
import { useApp } from "@/store"
import { Buttons, SheetButton, SheetContent, SheetFooter, SheetFrame, SheetTitle } from "~/asks/controls"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const DISCARD = "Discard notes"
const EXTEND = "Extend selection"

function rangeLabel(first: number, last: number) {
  return first === last ? `Line ${first + 1}` : `Lines ${first + 1}–${last + 1}`
}

function noteLabel(note: ReviewNote) {
  return `${REVIEW_DISPLAY_NAMES[note.label]} · ${rangeLabel(...note.range)}`
}

function NoteEditor({ note, save, cancel, remove }: {
  note: ReviewNote
  save: (note: ReviewNote) => void
  cancel: () => void
  remove?: () => void
}) {
  const [comment, setComment] = useState(note.comment)
  const trimmed = trimReviewText(comment)
  return <>
    <Text className="px-4 pt-3 text-sm font-medium text-foreground">{noteLabel(note)}</Text>
    <ScrollView className="mx-4 my-2 shrink border-l-2 border-primary pl-3" keyboardShouldPersistTaps="handled">
      <Text selectable className="font-mono text-sm text-muted-foreground">{note.quote}</Text>
    </ScrollView>
    <TextInput autoFocus multiline accessibilityLabel="Note" placeholder="What should change?" placeholderTextColorClassName="accent-muted-foreground"
      className="mx-4 min-h-20 max-h-36 rounded-md border border-border p-3 text-base text-foreground" textAlignVertical="top"
      value={comment} onChangeText={setComment} />
    <SheetFooter divider={false}>
      <Buttons>
        {remove && <IconButton icon={icons.delete} label="Delete note" onPress={remove} />}
        <SheetButton label={CANCEL_LABEL} onPress={cancel} />
        <SheetButton label="Save" tone="primary" disabled={!trimmed} onPress={() => save({ ...note, comment: trimmed })} />
      </Buttons>
    </SheetFooter>
  </>
}

function Passage({ source, notes, add, showNotes }: {
  source: ReviewSource
  notes: ReviewNote[]
  add: (note: ReviewNote) => void
  showNotes: () => void
}) {
  const lines = useMemo(() => sourceLines(source.text), [source.text])
  const [anchor, setAnchor] = useState(0)
  const [cursor, setCursor] = useState(0)
  const [extending, setExtending] = useState(false)
  const first = Math.min(anchor, cursor)
  const last = Math.max(anchor, cursor)
  const select = (index: number) => {
    if (!extending) setAnchor(index)
    setCursor(index)
  }
  const start = () => {
    setExtending(false)
    add({ id: randomId(), source, label: source.label, comment: "", ...selectedPassage(source.text, anchor, cursor) })
  }
  return <>
    <View className="gap-1 px-4 pb-2">
      {source.limited && <Text className="text-xs text-muted-foreground">Only output loaded in this row is available here.</Text>}
      {lines.length > 1 && <Text className="text-sm text-muted-foreground">{extending ? "Tap the other end of the passage." : "Tap a line, then use Extend selection to include more lines."}</Text>}
    </View>
    <FlatList keyExtractor={(_, index) => String(index)} data={lines} style={{ flexGrow: 0 }}
      ListEmptyComponent={<Text className="p-4 text-sm text-muted-foreground">No text is loaded for this passage.</Text>}
      renderItem={({ item, index }) => {
        const selected = index >= first && index <= last
        const marked = notes.some(note => note.source.key === source.key && index >= note.range[0] && index <= note.range[1])
        return <Pressable accessibilityRole="button" accessibilityState={{ selected }} accessibilityLabel={`Line ${index + 1}, ${item}${marked ? ", has note" : ""}`}
          className={`min-h-11 flex-row gap-2 px-4 py-2 ${selected ? "bg-accent" : "active:bg-muted"}`} onPress={() => select(index)}>
          <Text className="min-w-6 text-right font-mono text-sm text-muted-foreground">{index + 1}</Text>
          <Text className="flex-1 font-mono text-sm text-foreground">{item}</Text>
          {marked && <Icon icon={icons.note} size="sm" className="text-muted-foreground" />}
        </Pressable>
      }} />
    <SheetFooter>
      {lines.length > 0 && <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{rangeLabel(first, last)}</Text>}
      <Buttons>
        {lines.length > 1 && <Pressable accessibilityRole="checkbox" accessibilityLabel={EXTEND} accessibilityState={{ checked: extending }} onPress={() => setExtending(!extending)} className="min-h-11 flex-row items-center gap-2 px-2 active:bg-accent">
          <Icon icon={extending ? icons.option.checked : icons.option.unchecked} size="sm" className="text-foreground" />
          <Text className="text-sm text-foreground">{EXTEND}</Text>
        </Pressable>}
        <SheetButton label="Add note" tone="primary" disabled={!lines.length} onPress={start} />
      </Buttons>
      {notes.length > 0 && <SheetButton label={noteCount(notes.length, true)} icon={icons.note} onPress={showNotes} />}
    </SheetFooter>
  </>
}

export function ReviewSheet({ sessionId, sources = [], onClose }: { sessionId: string; sources?: ReviewSource[]; onClose: () => void }) {
  const notes = useApp(state => state.reviewNotes[sessionId] ?? NO_REVIEW_NOTES)
  const save = useApp(state => state.saveReviewNote)
  const remove = useApp(state => state.deleteReviewNote)
  const discard = useApp(state => state.discardReview)
  const compose = useApp(state => state.composeReview)
  const [source, setSource] = useState(sources[0])
  const [editing, setEditing] = useState<ReviewNote | null>(null)
  const [pending, setPending] = useState(!source)
  const [confirm, setConfirm] = useState(false)
  const cancel = () => setEditing(null)
  const cancelDiscard = () => setConfirm(false)
  const close = editing ? cancel : confirm ? cancelDiscard : onClose
  const deleteNote = () => {
    if (!editing) return
    remove(sessionId, editing.id)
    cancel()
    if (notes.length === 1 && !source) onClose()
  }
  const queued = pending && notes.length > 0
  return <SheetFrame visible testID="review-sheet" onClose={close} header={<SheetTitle icon={icons.note}>{REVIEW_PASSAGES}</SheetTitle>}>
    {source && <View className={editing || queued || confirm ? "hidden" : "shrink"}>
      <View className="flex-row items-center gap-2 px-4 py-2">
        {sources.length === 1 ? <Text className="text-sm font-medium text-foreground">{REVIEW_DISPLAY_NAMES[source.label]}</Text> : sources.map(entry => (
          <SheetButton key={entry.key} label={REVIEW_DISPLAY_NAMES[entry.label]} tone={source === entry ? "primary" : "outline"} onPress={() => setSource(entry)} />
        ))}
      </View>
      <Passage key={source.key} source={source} notes={notes} add={setEditing} showNotes={() => setPending(true)} />
    </View>}
    {editing ? <NoteEditor note={editing} cancel={cancel} remove={notes.some(note => note.id === editing.id) ? deleteNote : undefined}
      save={note => { save(sessionId, note); cancel(); setPending(true) }} /> : confirm ? (
      <SheetContent footer={<Buttons>
        <SheetButton label={CANCEL_LABEL} onPress={cancelDiscard} />
        <SheetButton label={DISCARD} tone="destructive" onPress={() => { discard(sessionId); onClose() }} />
      </Buttons>}>
        <Text className="text-base font-medium text-foreground">Discard all notes?</Text>
        <Text className="text-sm text-muted-foreground">This removes all pending notes from this session. You cannot undo it.</Text>
      </SheetContent>
    ) : queued && (
      <SheetContent footer={<Buttons>
        <SheetButton label={DISCARD} tone="ghost" onPress={() => setConfirm(true)} />
        <SheetButton label={SEND_REVIEW} tone="primary" onPress={() => { if (compose(sessionId)) onClose() }} />
      </Buttons>}>
        <Text accessibilityRole="header" className="text-base font-medium text-foreground">{noteCount(notes.length, true)}</Text>
        {notes.map(note => <Pressable key={note.id} accessibilityRole="button" accessibilityLabel={`Edit note, ${noteLabel(note)}, ${note.comment}`}
          onPress={() => setEditing(note)} className="gap-2 rounded-lg border border-border p-3 active:bg-accent">
          <View className="flex-row items-center justify-between">
            <Text className="text-xs text-muted-foreground">{noteLabel(note)}</Text>
            <Icon icon={icons.edit} size="sm" className="text-muted-foreground" />
          </View>
          <Text numberOfLines={3} className="border-l-2 border-border pl-2 font-mono text-sm text-muted-foreground">{note.quote}</Text>
          <Text className="text-base text-foreground">{note.comment}</Text>
        </Pressable>)}
        {source && <SheetButton label="Add another note" onPress={() => setPending(false)} />}
      </SheetContent>
    )}
  </SheetFrame>
}
