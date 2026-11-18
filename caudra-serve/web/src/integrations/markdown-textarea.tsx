import { useContext, useEffect, useId, useLayoutEffect, useRef, useState, type ComponentProps } from "react"
import { CircleDotIcon, CircleCheckIcon, GitMergeIcon, GitPullRequestDraftIcon, UserIcon, UsersIcon } from "lucide-react"
import { Textarea } from "#web/components/ui/textarea"
import { useApp } from "@/store"
import { IntegrationContent } from "./content"
import { COMPLETION_DELAY_MS, COMPLETION_LIMIT, completionTrigger, insertCompletion } from "./completion"

type Suggestion = { value: string; label: string; state: "open" | "closed" | "merged" | "draft" | "user" | "team" }
type Props = Omit<ComponentProps<typeof Textarea>, "value" | "onChange"> & { value: string; onValueChange: (text: string) => void }
const ICONS = { open: CircleDotIcon, closed: CircleCheckIcon, merged: GitMergeIcon, draft: GitPullRequestDraftIcon, user: UserIcon, team: UsersIcon }

export function MarkdownTextarea({ value, onValueChange, onKeyDown, onSelect, onBlur, onCompositionStart, onCompositionEnd, ...props }: Props) {
  const context = useContext(IntegrationContent)
  const client = useApp(state => state.integrationsClient)
  const input = useRef<HTMLTextAreaElement>(null)
  const caret = useRef<number | null>(null)
  const [composing, setComposing] = useState(false)
  const id = useId()
  const [selection, setSelection] = useState({ start: 0, end: 0 })
  const [dismissed, setDismissed] = useState<string | null>(null)
  const [found, setFound] = useState<{ key: string; items: Suggestion[] } | null>(null)
  const [active, setActive] = useState(0)
  const sigils = [...(context?.capabilities?.reference_sigils.map(item => item.sigil) ?? []), ...(context?.capabilities?.mentions ? ["@"] : [])]
  const trigger = !props.disabled && !props.readOnly && !composing ? completionTrigger(value, selection.start, selection.end, sigils) : null
  const key = trigger && context ? JSON.stringify([context.repo.host, context.repo.repo, trigger]) : null
  const visible = key !== null && key !== dismissed && found?.key === key && found.items.length > 0
  const items = visible ? found.items : []
  useEffect(() => {
    if (!key || key === dismissed || !context || !trigger) return
    let live = true
    const timer = setTimeout(() => {
      const request = trigger.sigil === "@"
        ? client.mentions(context.repo, trigger.query).then(result => result.items.map(item => ({ value: item.login, label: item.name ? `${item.login} · ${item.name}` : item.login, state: item.team ? "team" as const : "user" as const })))
        : client.references(context.repo, trigger.sigil, trigger.query).then(result => result.items.map(item => ({ value: String(item.number), label: `${trigger.sigil}${item.number} ${item.title}`, state: item.draft ? "draft" as const : item.state })))
      void request.then(items => { if (live) { setFound({ key, items: items.slice(0, COMPLETION_LIMIT) }); setActive(0) } }, () => { if (live) setFound(null) })
    }, COMPLETION_DELAY_MS)
    return () => { live = false; clearTimeout(timer) }
  }, [key, dismissed, client, context])
  useLayoutEffect(() => {
    if (caret.current === null) return
    input.current?.setSelectionRange(caret.current, caret.current)
    setSelection({ start: caret.current, end: caret.current })
    caret.current = null
  }, [value])
  const select = () => { if (input.current) setSelection({ start: input.current.selectionStart, end: input.current.selectionEnd }) }
  const accept = (item: Suggestion) => {
    if (!trigger) return
    const next = insertCompletion(value, trigger, item.value)
    caret.current = next.caret
    setFound(null); setDismissed(key)
    onValueChange(next.text)
    input.current?.focus()
  }
  return <div className="relative">
    <Textarea {...props} ref={input} value={value} aria-autocomplete={context ? "list" : undefined} aria-controls={visible ? id : undefined} aria-expanded={context ? visible : undefined} aria-activedescendant={visible ? `${id}-${active}` : undefined}
      onChange={event => { setDismissed(null); onValueChange(event.target.value); select() }}
      onSelect={event => { select(); onSelect?.(event) }}
      onBlur={event => { setDismissed(key); onBlur?.(event) }}
      onCompositionStart={event => { setComposing(true); setFound(null); onCompositionStart?.(event) }}
      onCompositionEnd={event => { setComposing(false); select(); onCompositionEnd?.(event) }}
      onKeyDown={event => {
        if (composing || event.nativeEvent.isComposing) return
        if (visible && !event.ctrlKey && !event.metaKey && !event.altKey) {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); event.stopPropagation(); setActive(index => (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length); return }
          if (event.key === "Enter" || event.key === "Tab") { event.preventDefault(); event.stopPropagation(); accept(items[active]!); return }
        }
        if (key && key !== dismissed && event.key === "Escape") { event.preventDefault(); event.stopPropagation(); setDismissed(key); return }
        onKeyDown?.(event)
      }} />
    {visible && <div id={id} role="listbox" aria-label="Markdown suggestions" className="absolute inset-x-0 top-full z-50 mt-1 max-h-64 overflow-auto rounded-md border bg-popover p-1 shadow-md">
      {items.map((item, index) => {
        const Icon = ICONS[item.state]
        return <button key={`${item.state}:${item.value}`} id={`${id}-${index}`} type="button" role="option" aria-selected={active === index} tabIndex={-1} className={`flex min-h-9 w-full items-center gap-2 rounded px-2 text-left text-sm pointer-coarse:min-h-11 ${active === index ? "bg-accent text-accent-foreground" : ""}`} onPointerDown={event => event.preventDefault()} onClick={() => accept(item)}><Icon aria-hidden className="size-4 shrink-0" /><span className="truncate">{item.label}</span><span className="sr-only">{item.state}</span></button>
      })}
    </div>}
  </div>
}
