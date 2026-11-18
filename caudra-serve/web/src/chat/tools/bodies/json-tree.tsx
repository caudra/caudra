import { useState } from "react"

import { brief, SUMMARY_CHARS } from "@/chat/budget"
import { BoundedText } from "#web/chat/show-more"
import { Entries } from "#web/chat/tools/bodies/kit"
import { Button } from "#web/components/ui/button"

/** Levels a tree shows open before the reader opens more. */
const OPEN_LEVELS = 2

function countOf(value: object): string {
  const size = Array.isArray(value) ? value.length : Object.keys(value).length
  const noun = Array.isArray(value) ? (size === 1 ? "item" : "items") : size === 1 ? "key" : "keys"
  return `${size} ${noun}`
}

export function showWhole(characters: number): string {
  return `Show all · ${characters.toLocaleString()} characters`
}

/** A value, a long string cut to a summary until the reader asks for all of it, a page at a time. */
function Leaf({ value }: { value: unknown }) {
  const [whole, setWhole] = useState(false)
  const type = value === null ? "null" : typeof value
  const text = typeof value === "string" ? JSON.stringify(value) : String(value)
  if (text.length <= SUMMARY_CHARS)
    return (
      <span className="json-leaf" data-type={type}>
        {text}
      </span>
    )
  if (whole) return <BoundedText text={text} className="json-leaf json-leaf-whole" />
  return (
    <>
      <span className="json-leaf" data-type={type}>
        {brief(text)}
      </span>{" "}
      <Button type="button" variant="link" size="xs" className="px-0 pointer-coarse:min-h-11" onClick={() => setWhole(true)}>
        {showWhole(text.length)}
      </Button>
    </>
  )
}

function Branch({ name, value, level }: { name: string | null; value: unknown; level: number }) {
  const [open, setOpen] = useState(level < OPEN_LEVELS)
  if (value === null || typeof value !== "object")
    return (
      <li>
        {name !== null && <span className="json-key">{brief(name)}: </span>}
        <Leaf value={value} />
      </li>
    )
  const entries = Object.entries(value)
  return (
    <li>
      <button type="button" className="json-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
        {name !== null && <span className="json-key">{brief(name)}: </span>}
        <span className="json-count">
          {Array.isArray(value) ? "[ ]" : "{ }"} {countOf(value)}
        </span>
      </button>
      {open && entries.length > 0 && (
        <Entries entries={entries} list="ul" className="json-level">
          {([key, child]) => <Branch key={key} name={key} value={child} level={level + 1} />}
        </Entries>
      )}
    </li>
  )
}

/** A JSON value as a tree whose objects and arrays open and close, a page of keys at a time. */
export function JsonTree({ value }: { value: unknown }) {
  return (
    <ul className="json-tree" data-testid="json-tree">
      <Branch name={null} value={value} level={0} />
    </ul>
  )
}
