"use dom"

import { DomPage } from "~/dom/page"

import "#web/workbench/workbench.css"

import type { DOMProps } from "expo/dom"
import { useEffect, useRef } from "react"

import CodeEditor from "#web/workbench/code-editor"

const NO_REVEAL = 0

/**
 * The web workbench's editor on one file. It tells the app when the text stops or starts matching
 * what was last saved, and hands the text over once for each save the app asks for.
 */
export default function EditorDom({
  path,
  value,
  line,
  dark,
  saves,
  onDirty,
  onSave,
}: {
  path: string
  /** The file as read; a new value replaces the text. */
  value: string
  line: number
  dark: boolean
  /** Counts the app's requests to save. */
  saves: number
  onDirty: (dirty: boolean) => Promise<void>
  /** Writes `text`, answering whether it was saved. */
  onSave: (text: string) => Promise<boolean>
  dom?: DOMProps
}) {
  const text = useRef(value)
  const saved = useRef(value)
  const dirty = useRef(false)
  const callbacks = useRef({ onDirty, onSave })
  callbacks.current = { onDirty, onSave }

  const report = useRef(() => {
    const changed = text.current !== saved.current
    if (changed === dirty.current) return
    dirty.current = changed
    void callbacks.current.onDirty(changed)
  }).current

  const save = useRef(() => {
    const sent = text.current
    void callbacks.current.onSave(sent).then((written) => {
      if (!written) return
      saved.current = sent
      report()
    })
  }).current

  useEffect(() => {
    saved.current = value
    report()
  }, [value, report])

  useEffect(() => {
    if (saves > 0) save()
  }, [saves, save])

  return (
    <DomPage dark={dark}>
      <CodeEditor
        path={path}
        value={value}
        line={line}
        reveal={NO_REVEAL}
        onChange={(next) => {
          text.current = next
          report()
        }}
        save={save}
      />
    </DomPage>
  )
}
