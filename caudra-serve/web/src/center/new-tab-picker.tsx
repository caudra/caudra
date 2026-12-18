import { useState } from "react"

import { useMachineNotes, useNewTabItems, type NewTabItem } from "#web/center/new-tab-items"
import type { GroupId } from "@/center/model"
import { ListPicker } from "#web/components/list-picker"
import { NO_PROJECTS } from "@/projects/api"

export const NEW_PICKER_TITLE = "New"

/** The `+` menu's items in a dialog the keyboard opens, for pane `group`.
 * An item with places to choose from lists them next. */
export function NewTabPicker({ group, close }: { group: GroupId; close: () => void }) {
  const items = useNewTabItems(group, close).flatMap((section) => section.items)
  const [choosing, setChoosing] = useState<NewTabItem["id"] | null>(null)
  const chosen = items.find((item) => item.id === choosing)
  if (chosen?.places) return <PlacePicker key={chosen.id} item={chosen} close={close} back={() => setChoosing(null)} />
  return (
    <ListPicker
      title={NEW_PICKER_TITLE}
      description="Open a new tab in this pane."
      label="Filter"
      close={close}
      items={items.map((item) => ({
        key: item.id,
        label: item.label,
        icon: item.icon,
        note: item.note,
        disabled: item.disabled,
        testId: item.id,
        pick: item.places ? () => setChoosing(item.id) : item.run!,
      }))}
    />
  )
}

function PlacePicker({ item, close, back }: { item: NewTabItem; close: () => void; back: () => void }) {
  const places = item.places ?? []
  const { names, refusals } = useMachineNotes([...new Set(places.map((place) => place.node))])
  return (
    <ListPicker
      title={item.label}
      description={places.length === 0 ? (item.empty ?? NO_PROJECTS) : "Backspace goes back."}
      label="Filter"
      close={close}
      back={back}
      items={places.map((place) => {
        const refusal = item.refuses ? refusals[place.node] : null
        return { key: place.key, label: place.label, note: refusal ?? names[place.node], disabled: refusal != null, testId: "open-in", pick: place.open }
      })}
    />
  )
}
