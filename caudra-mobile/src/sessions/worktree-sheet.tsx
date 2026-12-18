import { useCallback, useContext } from "react"
import { ActivityIndicator, Text, TextInput } from "react-native"

import type { NodeId } from "@/lib/node"
import type { FreshWorktree } from "@/sessions/start"
import { StoreContext } from "@/store"
import { qualifiedRef } from "@/workbench/compare"
import { BottomSheet, OptionRow, SheetTitle } from "~/asks/controls"
import { useRead } from "~/receipt/read"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"

export const DETAILS = "Worktree details"
const NAME = "Branch name"
const AUTOMATIC = "Automatic"
const BASE = "Start from"
const LAST_COMMIT = "Last commit in this checkout"
const CLEAN = "Uncommitted changes stay in this checkout."

interface Props {
  node: NodeId
  fresh: FreshWorktree
  change: (choice: FreshWorktree) => void
  close: () => void
}

export function WorktreeSheet({ node, fresh, change, close }: Props) {
  const store = useContext(StoreContext)!
  const worktree = fresh.source
  const refs = useRead(useCallback(() => store.getState().worktreeClient({ node, worktree }).refs(), [store, node, worktree]))
  const branches = refs?.value ? [
    ...refs.value.branches.map(({ name }) => ({ name, base: qualifiedRef("branch", name) })),
    ...refs.value.remotes.map(({ name }) => ({ name, base: qualifiedRef("remote", name) })),
  ] : []
  return (
    <BottomSheet testID="worktree-details" visible onClose={close} header={<SheetTitle icon={icons.changes}>{DETAILS}</SheetTitle>}
      footer={<Button label="Done" testID="details-done" onPress={close} />}>
      <Text className="text-sm font-medium text-foreground">{NAME}</Text>
      <TextInput testID="branch-name" accessibilityLabel={NAME} value={fresh.branch ?? ""} onChangeText={branch => change({ ...fresh, branch })}
        autoCapitalize="none" autoCorrect={false} placeholder={AUTOMATIC} placeholderTextColorClassName="accent-muted-foreground"
        className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground" />
      <Text className="text-sm font-medium text-foreground">{BASE}</Text>
      <OptionRow testID="base-head" label={LAST_COMMIT} description={CLEAN} many={false} picked={fresh.base === undefined} onPress={() => change({ ...fresh, base: undefined })} />
      {!refs && <ActivityIndicator />}
      {refs?.error && <Notice tone="warning" text={refs.error} />}
      {branches.map(({ name, base }) => <OptionRow key={base} testID={`base-${base}`} label={name} many={false}
        picked={fresh.base === base} onPress={() => change({ ...fresh, base })} />)}
    </BottomSheet>
  )
}
