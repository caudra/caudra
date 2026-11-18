import { useEffect, useState } from "react"
import type { LanguageDescription } from "@codemirror/language"

import type { TabId } from "@/center/model"
import { ListPicker, type PickerItem } from "#web/components/list-picker"
import { useApp } from "@/store"
import { languageList } from "./language"
import { AUTO_DETECT, CHANGE_LANGUAGE, PLAIN_TEXT } from "./language-names"

/** Picks the language the editor of tab `id` shows, or lets its name and text decide again. */
export default function LanguagePicker({ id }: { id: TabId }) {
  const setLanguage = useApp(state => state.setTabLanguage)
  const setChoosing = useApp(state => state.setChoosingLanguage)
  const close = () => setChoosing(null)
  const chosen = useApp(state => {
    const tab = state.center.tabs[id]
    return tab?.kind === "file" || tab?.kind === "untitled" ? (tab.language ?? null) : null
  })
  const [languages, setLanguages] = useState<LanguageDescription[]>([])
  useEffect(() => {
    void languageList().then(setLanguages)
  }, [])
  const pick = (language: string | null) => () => {
    setLanguage(id, language)
    close()
  }
  const items: PickerItem[] = [
    { key: AUTO_DETECT, label: AUTO_DETECT, note: chosen === null ? "Current" : null, testId: "language-auto", pick: pick(null) },
    { key: PLAIN_TEXT, label: PLAIN_TEXT, note: chosen === PLAIN_TEXT ? "Current" : null, testId: "language-option", pick: pick(PLAIN_TEXT) },
    ...languages.map(language => ({
      key: language.name,
      label: language.name,
      note: chosen === language.name ? "Current" : language.extensions.slice(0, 3).map(extension => `.${extension}`).join(" "),
      testId: "language-option",
      pick: pick(language.name),
    })),
  ]
  return <ListPicker title={CHANGE_LANGUAGE} description="The language this editor highlights and folds by." label="Language" items={items} close={close} />
}
