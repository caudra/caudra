import { lazy, Suspense, useEffect, useState, useSyncExternalStore } from "react"

import { untitledTitle, type CenterTab, type TabId } from "@/center/model"
import { dispatchKey, keyContext } from "#web/lib/keybindings"
import { CiteToSession } from "#web/sessions/cite-to-session"
import { useApp } from "@/store"
import { guessable, guessLanguage } from "./guess"
import { detect } from "./language"
import { PLAIN_TEXT } from "./language-names"
import "./workbench.css"

const CodeEditor = lazy(() => import("./code-editor"))
const DETECT_DELAY_MS = 300
export const UNKEPT = "This browser refused to keep the text. Save the file before you close the page."
export const SELECT_LANGUAGE = "Select a language"

type UntitledTabProps = { id: TabId; tab: Extract<CenterTab, { kind: "untitled" }>; focused: boolean }

/** A file not saved anywhere yet. Its text stays in this browser, its language
 * follows what its start gives away until the user picks one, and saving asks where. */
export default function UntitledTab({ id, tab, focused }: UntitledTabProps) {
  const drafts = useApp(state => state.untitled)
  const setSavingAs = useApp(state => state.setSavingAs)
  const setShownLanguage = useApp(state => state.setShownLanguage)
  const choose = useApp(state => state.setChoosingLanguage)
  const [text, setText] = useState(() => drafts.text(tab.nonce))
  const [detected, setDetected] = useState(() => detect(text))
  const unkept = useSyncExternalStore(drafts.subscribe, () => drafts.unkept(tab.nonce))
  const [opened] = useState(focused)
  const [guess] = useState(() => guessLanguage(fetch, localStorage))
  useEffect(() => {
    if (tab.language !== undefined) return
    const asking = new AbortController()
    const timer = setTimeout(() => {
      const marked = detect(text)
      if (marked !== null || !guessable(text)) setDetected(marked)
      else guess(text, asking.signal).then(setDetected, () => {})
    }, DETECT_DELAY_MS)
    return () => {
      clearTimeout(timer)
      asking.abort()
    }
  }, [text, tab.language, guess])
  useEffect(() => {
    if (!focused) return
    const handle = (event: KeyboardEvent) => dispatchKey(event, [{ id: "save", keys: "mod+s", label: "Save file", when: context => !context.dialog && !context.terminal, run: () => setSavingAs({ id }) }], keyContext(event.target, true), /Mac|iPhone|iPad/.test(navigator.platform))
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [focused, id, setSavingAs])
  return <CiteToSession source={{ kind: "other", key: `untitled:${tab.nonce}` }}><div className="workbench flex min-h-0 min-w-0 flex-1 flex-col">
    {unkept && <p role="alert" className="wb-error">{UNKEPT}</p>}
    {text === "" && tab.language === undefined && <p className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">
      <button type="button" className="underline underline-offset-2 hover:text-foreground" onClick={() => choose(id)}>{SELECT_LANGUAGE}</button>, or start typing.
    </p>}
    <Suspense fallback={<p className="wb-empty">Loading editor…</p>}>
      <CodeEditor
        path={untitledTitle(tab)}
        language={tab.language ?? detected ?? PLAIN_TEXT}
        onLanguage={name => setShownLanguage(id, name)}
        autoFocus={opened}
        value={text}
        line={1}
        reveal={0}
        onChange={next => { setText(next); drafts.set(tab.nonce, next) }}
        save={() => setSavingAs({ id })}
      />
    </Suspense>
  </div></CiteToSession>
}
