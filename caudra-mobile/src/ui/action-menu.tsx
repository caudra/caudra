import { BottomSheet, SheetTitle } from "~/asks/controls"
import { ListRow, type ListRowProps } from "~/ui/list-row"

type Action = Pick<ListRowProps, "icon" | "title" | "meta" | "disabled" | "testID"> & { onPress: () => void }

export function ActionMenu({ title, visible, testID, actions, onClose }: { title: string; visible: boolean; testID: string; actions: Action[]; onClose: () => void }) {
  return <BottomSheet header={<SheetTitle>{title}</SheetTitle>} visible={visible} testID={testID} onClose={onClose}>
    {actions.map(({ onPress, ...row }) => <ListRow key={row.testID ?? row.title} {...row} onPress={() => { onClose(); onPress() }} />)}
  </BottomSheet>
}
