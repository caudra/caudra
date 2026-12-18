import { Stack } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { memo, useEffect, useRef, useState, type ComponentRef } from "react"
import { ScrollView, Text, TextInput, View } from "react-native"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { AT_END_PX } from "@/chat/follow"
import { safePreview } from "@/headless/asks"
import { DISCLOSURE, INCOGNITO, UNAVAILABLE, useIncognito, useIncognitoAvailable, type PrivateChat, type PrivateTurn } from "@/incognito"
import { SELF_NODE } from "@/lib/node"
import { useApp } from "@/store"
import { nodeLabel } from "@/store/nodes"
import { Buttons, SheetContent, SheetFrame, SheetTitle } from "~/asks/controls"
import { Markdown } from "~/markdown/markdown"
import { useLeaveScreen } from "~/navigation/leave-screen"
import { useServerName } from "~/servers/use-server-name"
import { Button } from "~/ui/button"
import { copyText } from "~/ui/clipboard"
import { confirmAction } from "~/ui/confirm-action"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { HeaderAction } from "~/workbench/header-action"

const FILL = { flex: 1 }
const FOOTER_GAP_PX = 12
const DISCARD = "Discard"
const QUESTION = "Ask a question"
type Permission = PrivateChat["permissions"][number]

export function useIncognitoTarget(chat: PrivateChat | undefined) {
  const serverName = useServerName()
  const machine = useApp(state => chat && chat.node !== SELF_NODE ? nodeLabel(state, chat.node) : serverName)
  return [machine, chat?.cwd, chat?.model].filter(Boolean).join(" · ")
}

function Review({ ask, decide }: { ask: Permission; decide: (allow: boolean) => void }) {
  const [open, setOpen] = useState<Permission>()
  const [seen, setSeen] = useState<Permission>()
  const readable = ask.detail.trim() && safePreview(ask.tool) && safePreview(ask.detail.replace(/[\n\t]/g, ""))
  return <>
    <Button label={`Review ${ask.tool}`} icon={icons.permission} onPress={() => setOpen(ask)} />
    {open === ask && <SheetFrame testID="incognito-review" visible onClose={() => setOpen(undefined)} header={<SheetTitle icon={icons.permission}>{ask.tool}</SheetTitle>}>
      <SheetContent onEndReached={() => setSeen(ask)} footer={<Buttons>
        <Button label="Allow once" icon={icons.approve} tone="primary" disabled={seen !== ask || !readable} onPress={() => decide(true)} />
        <Button label="Deny" icon={icons.deny} onPress={() => decide(false)} />
      </Buttons>}>
        <Text selectable className="font-mono text-sm text-foreground">{ask.detail}</Text>
        {!readable && <Notice tone="warning" text="Caudra can't show this request safely. Deny it or stop the reply." />}
      </SheetContent>
    </SheetFrame>}
  </>
}

const Turn = memo(function Turn({ turn, live }: { turn: PrivateTurn; live: boolean }) {
  return <View className="gap-2">
    <View className="flex-row items-start rounded-xl bg-muted pl-3">
      <Text selectable className="flex-1 py-3 text-base text-foreground">{turn.question}</Text>
      <IconButton icon={icons.copy} label="Copy question" onPress={() => void copyText(turn.question)} />
    </View>
    {turn.tools.map((tool, i) => <Text key={i} className="font-mono text-xs text-muted-foreground">{tool}</Text>)}
    {!!turn.answer && <View className="flex-row items-start">
      <View className="min-w-0 flex-1"><Markdown text={turn.answer} streaming={live} incognito /></View>
      <IconButton icon={icons.copy} label="Copy reply" onPress={() => void copyText(turn.answer)} />
    </View>}
    {turn.error && <Notice tone="danger" text={turn.error} />}
  </View>
})

const ChatHeader = memo(function ChatHeader({ id }: { id: string }) {
  const chats = useApp(state => state.incognito)
  const discard = () => confirmAction("Discard this Incognito chat?", "You won't be able to reopen it.", DISCARD, () => chats.close(id))
  return <Stack.Screen options={{ title: `${INCOGNITO} · Read-only`, headerRight: ({ tintColor }) => (
    <HeaderAction testID="discard-incognito" label={DISCARD} tint={tintColor} onPress={discard} />
  ) }} />
})

export function IncognitoChat({ id }: { id: string }) {
  const chats = useApp(state => state.incognito)
  const chat = useIncognito(state => state[id])
  const online = useApp(state => state.connection === "online")
  const available = useIncognitoAvailable(online ? chat?.node : undefined)
  const target = useIncognitoTarget(chat)
  const leave = useLeaveScreen()
  const headerHeight = useHeaderHeight()
  const { bottom } = useSafeAreaInsets()
  const scroll = useRef<ComponentRef<typeof ScrollView>>(null)
  const following = useRef(true)
  useEffect(() => {
    if (!chat) leave()
  }, [chat, leave])
  if (!chat) return null

  const follow = () => {
    if (following.current) scroll.current?.scrollToEnd({ animated: false })
  }
  const ask = chat.permissions[0]
  return <KeyboardAvoidingView behavior="padding" keyboardVerticalOffset={headerHeight} style={FILL}>
    <ChatHeader id={id} />
    <ScrollView testID="incognito-chat" ref={scroll} className="flex-1" contentContainerClassName="gap-4 p-4" keyboardShouldPersistTaps="handled"
      onContentSizeChange={follow} onLayout={follow} onScroll={({ nativeEvent: { contentOffset, layoutMeasurement, contentSize } }) => {
        following.current = contentOffset.y + layoutMeasurement.height >= contentSize.height - AT_END_PX
      }}>
      <View className="gap-1">
        <Text className="text-sm font-medium text-foreground">{target}</Text>
        <Text className="text-sm text-muted-foreground">{DISCLOSURE} Back keeps this chat open.</Text>
      </View>
      {chat.turns.map((turn, index) => <Turn key={index} turn={turn} live={chat.running && index === chat.turns.length - 1} />)}
    </ScrollView>
    <View className="gap-2 border-t border-border px-3 pt-3" style={{ paddingBottom: bottom + FOOTER_GAP_PX }}>
      {chat.error && <Notice tone="danger" text={chat.error} />}
      {available === false && <Notice text={UNAVAILABLE} />}
      {ask && <Review key={ask.id} ask={ask} decide={allow => chats.decide(id, ask.id, allow)} />}
      <View className="flex-row items-end gap-1 rounded-xl border border-border p-1">
        <TextInput testID="incognito-question" multiline value={chat.draft} onChangeText={text => chats.draft(id, text)} accessibilityLabel={QUESTION} placeholder={QUESTION}
          autoCorrect={false} autoComplete="off" importantForAutofill="no" spellCheck={false} placeholderTextColorClassName="accent-muted-foreground"
          className="min-h-11 max-h-32 min-w-0 flex-1 px-2 py-2.5 text-base leading-6 text-foreground" />
        {chat.running ? <IconButton testID="incognito-stop" icon={icons.stop} label="Stop" onPress={() => chats.stop(id)} />
          : <IconButton testID="incognito-send" icon={icons.send} label="Send" disabled={!available || !online || !chat.draft.trim()} onPress={() => {
            following.current = true
            chats.send(id)
          }} />}
      </View>
    </View>
  </KeyboardAvoidingView>
}
