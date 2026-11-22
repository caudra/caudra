import { useEffect, useRef, useState } from "react"
import { Alert, View } from "react-native"
import { Stack, useLocalSearchParams, usePreventRemove } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { errorMessage } from "@/lib/error-message"
import { baseName } from "@/lib/paths"
import { nodeIdSchema } from "@/lib/node"
import EditorDom from "~/dom/editor"
import { useDark } from "~/dom/use-dark"
import type { FilePlace } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { nativeNotifier } from "~/servers/notifier"
import { ServerScreen } from "~/servers/server-screen"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"
import { HeaderAction } from "~/workbench/header-action"
import { useWorktreeFile, type FileState } from "~/workbench/use-file"

const SAVE = "Save"
const DISCARD = "Discard"
const CANCEL = "Cancel"
const UNSAVED_TITLE = "Save your changes?"
const UNSAVED_DETAIL = "This file has changes that are not saved yet."
const SAVING = "Saving…"
const LOADING = "Loading…"
const BINARY = "This file is not text, so it does not open in the editor."
const FIRST_LINE = 1
const FILL = { flex: 1 }
const DOM_STYLE = { style: FILL }

function FileNotice({ file }: { file: Exclude<FileState, { kind: "text" }> }) {
  const text = file.kind === "loading" ? LOADING : file.kind === "binary" ? BINARY : file.message
  return <Notice testID="file-notice" className={SCREEN_NOTICE} tone={file.kind === "failed" ? "danger" : file.kind === "binary" ? "warning" : "info"} text={text} />
}

function FileEditor({ connection, place }: { connection: ServerConnection; place: FilePlace }) {
  const { file, save } = useWorktreeFile(connection, place)
  const dark = useDark()
  const [dirty, setDirty] = useState(false)
  const [saving, setSaving] = useState(false)
  const [saves, setSaves] = useState(0)
  const [leaving, setLeaving] = useState(false)
  const leave = useRef(() => {})
  const leaveAfterSave = useRef(false)
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()

  async function write(text: string): Promise<boolean> {
    try {
      await save(text)
      if (leaveAfterSave.current) setLeaving(true)
      return true
    } catch (error) {
      leaveAfterSave.current = false
      nativeNotifier.error(errorMessage(error))
      return false
    } finally {
      setSaving(false)
    }
  }

  function requestSave() {
    setSaving(true)
    setSaves((count) => count + 1)
  }

  usePreventRemove(dirty && !leaving, ({ repeat }) => {
    leave.current = repeat
    Alert.alert(UNSAVED_TITLE, UNSAVED_DETAIL, [
      { text: CANCEL, style: "cancel" },
      { text: DISCARD, style: "destructive", onPress: () => setLeaving(true) },
      {
        text: SAVE,
        onPress: () => {
          leaveAfterSave.current = true
          requestSave()
        },
      },
    ])
  })

  useEffect(() => {
    if (leaving) leave.current()
  }, [leaving])

  return (
    <View testID="file-screen" className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
      <Stack.Screen
        options={{
          title: baseName(place.path),
          headerRight: ({ tintColor }) => (
            <HeaderAction
              testID="file-save"
              label={saving ? SAVING : SAVE}
              tint={tintColor}
              disabled={!dirty || saving || file.kind !== "text"}
              onPress={requestSave}
            />
          ),
        }}
      />
      {file.kind === "text" ? (
        <KeyboardAvoidingView behavior="padding" keyboardVerticalOffset={headerHeight} style={FILL}>
          <EditorDom
            path={place.path}
            value={file.contents}
            line={place.line ?? FIRST_LINE}
            dark={dark}
            saves={saves}
            onDirty={async (next) => setDirty(next)}
            onSave={write}
            dom={DOM_STYLE}
          />
        </KeyboardAvoidingView>
      ) : (
        <FileNotice file={file} />
      )}
    </View>
  )
}

export default function FileRoute() {
  const params = useLocalSearchParams<{ node: string; worktree: string; path: string; instance?: string; line?: string }>()
  const place: FilePlace = {
    node: nodeIdSchema.parse(params.node),
    worktree: params.worktree,
    path: params.path,
    ...(params.instance === undefined ? {} : { instance: params.instance }),
    ...(params.line === undefined ? {} : { line: Number(params.line) }),
  }
  return <ServerScreen>{(connection) => <FileEditor key={`${place.worktree}:${place.path}`} connection={connection} place={place} />}</ServerScreen>
}
