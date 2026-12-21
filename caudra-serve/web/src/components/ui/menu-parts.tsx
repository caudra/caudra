import { Fragment } from "react"

import type { RowAction } from "#web/components/surfaces/list-card"
import {
  ContextMenuCheckboxItem, ContextMenuItem, ContextMenuLabel, ContextMenuPortal, ContextMenuRadioGroup, ContextMenuRadioItem,
  ContextMenuSeparator, ContextMenuShortcut, ContextMenuSub, ContextMenuSubContent, ContextMenuSubTrigger,
} from "#web/components/ui/context-menu"
import {
  DropdownMenuCheckboxItem, DropdownMenuItem, DropdownMenuLabel, DropdownMenuPortal, DropdownMenuRadioGroup, DropdownMenuRadioItem,
  DropdownMenuSeparator, DropdownMenuShortcut, DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger,
} from "#web/components/ui/dropdown-menu"

const PARTS = {
  context: {
    Item: ContextMenuItem, Label: ContextMenuLabel, Separator: ContextMenuSeparator, Shortcut: ContextMenuShortcut,
    Portal: ContextMenuPortal, Sub: ContextMenuSub, SubTrigger: ContextMenuSubTrigger, SubContent: ContextMenuSubContent,
    CheckboxItem: ContextMenuCheckboxItem, RadioGroup: ContextMenuRadioGroup, RadioItem: ContextMenuRadioItem,
  },
  dropdown: {
    Item: DropdownMenuItem, Label: DropdownMenuLabel, Separator: DropdownMenuSeparator, Shortcut: DropdownMenuShortcut,
    Portal: DropdownMenuPortal, Sub: DropdownMenuSub, SubTrigger: DropdownMenuSubTrigger, SubContent: DropdownMenuSubContent,
    CheckboxItem: DropdownMenuCheckboxItem, RadioGroup: DropdownMenuRadioGroup, RadioItem: DropdownMenuRadioItem,
  },
}

export type MenuKind = keyof typeof PARTS

export function menuParts(kind: MenuKind) {
  return PARTS[kind]
}

export function MenuActions({ kind, actions, beforeSelect }: {
  kind: MenuKind
  actions: RowAction[]
  beforeSelect?: (action: RowAction) => void
}) {
  const { Item, Separator, Shortcut } = menuParts(kind)
  return actions.map((action) => {
    if (action.visible && !action.visible()) return null
    const { label, icon: Icon, shortcut, destructive, disabled, testId } = action
    return (
      <Fragment key={label}>
        {kind === "context" && destructive && <Separator />}
        <Item
          variant={destructive ? "destructive" : "default"}
          disabled={disabled}
          data-testid={testId}
          onSelect={() => { beforeSelect?.(action); action.onSelect() }}
        >
          {Icon && <Icon aria-hidden />}
          {label}
          {shortcut && <Shortcut aria-hidden>{shortcut}</Shortcut>}
        </Item>
      </Fragment>
    )
  })
}
