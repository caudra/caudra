import type { Element, Root, RootContent, Text } from "hast"
import type { Autolink, Repo } from "@/integrations/schema"
import { sameHost } from "@/integrations/connection"

const TOKENS = /[A-Za-z0-9_./@#!-]+/g
const NAME = /^[A-Za-z0-9_][A-Za-z0-9_.-]*$/
const REPOSITORY = /^[A-Za-z0-9_.-]+(?:\/[A-Za-z0-9_.-]+)+$/
const NUMBER = /^[0-9]{1,15}$/
const SHA = /^[a-fA-F0-9]{7,40}$/
const SKIP = new Set(["a", "pre", "code", "script", "style", "textarea"])

export function autolinkUrl(rule: Autolink, context: Repo, token: string): string | null {
  const values: Record<string, string> = { host: context.host, repo: context.repo }
  const sigil = rule.sigil ?? ""
  if (rule.form === "number") {
    if (!sigil || !token.startsWith(sigil) || !NUMBER.test(token.slice(sigil.length))) return null
    values.number = token.slice(sigil.length)
  } else if (rule.form === "repo_number") {
    const at = sigil ? token.lastIndexOf(sigil) : -1
    if (at < 0 || !REPOSITORY.test(token.slice(0, at)) || !NUMBER.test(token.slice(at + sigil.length))) return null
    values.repo = token.slice(0, at); values.number = token.slice(at + sigil.length)
  } else if (rule.form === "commit") {
    if (!SHA.test(token) || !/[a-f]/i.test(token)) return null
    values.sha = token
  } else if (rule.form === "user") {
    if (!token.startsWith("@") || !NAME.test(token.slice(1))) return null
    values.login = token.slice(1)
  } else {
    const parts = token.startsWith("@") ? token.slice(1).split("/") : []
    if (parts.length !== 2 || !parts.every(part => NAME.test(part))) return null
    values.org = parts[0]!; values.team = parts[1]!
  }
  const target = rule.url.replace(/\{([a-z]+)\}/g, (_, name: string) => name === "host" ? context.host : (values[name] ?? "").split("/").map(encodeURIComponent).join("/"))
  try {
    const url = new URL(target, `https://${context.host}`)
    return url.protocol === "https:" && !url.username && !url.password ? url.href : null
  } catch { return null }
}

export function autolinkText(text: string, context: Repo, rules: Autolink[]): (Element | Text)[] {
  const nodes: (Element | Text)[] = []
  let start = 0
  for (const match of text.matchAll(TOKENS)) {
    if (/[\p{L}\p{N}_]/u.test(text[match.index - 1] ?? "") || /[\p{L}\p{N}_]/u.test(text[match.index + match[0].length] ?? "")) continue
    let end = match[0].length
    while (end > 0 && match[0][end - 1] === ".") end--
    const token = match[0].slice(0, end)
    const href = rules.map(rule => autolinkUrl(rule, context, token)).find(Boolean)
    if (!href) continue
    if (match.index > start) nodes.push({ type: "text", value: text.slice(start, match.index) })
    nodes.push({ type: "element", tagName: "a", properties: { href }, children: [{ type: "text", value: token }] })
    start = match.index + token.length
  }
  if (start < text.length) nodes.push({ type: "text", value: text.slice(start) })
  return nodes
}

export function rehypeAutolinks(context: Repo, rules: Autolink[]) {
  return () => (tree: Root) => {
    const visit = <T extends RootContent>(children: T[]): (T | Element | Text)[] => children.flatMap<T | Element | Text>(child => {
      if (child.type === "text") return autolinkText(child.value, context, rules)
      if (child.type === "element" && !SKIP.has(child.tagName)) child.children = visit(child.children)
      return [child]
    })
    tree.children = visit(tree.children)
  }
}

export function numberedLink(href: string, context: Repo, rules: Autolink[], requestUrl?: string): { repo: string; number: number; sigil: string } | null {
  let url: URL
  try { url = new URL(href) } catch { return null }
  if (url.protocol !== "https:" || !sameHost(url.host, context.host) || url.search || url.hash || url.username || url.password) return null
  const number = url.pathname.split("/").at(-1) ?? ""
  if (!NUMBER.test(number)) return null
  for (const rule of rules) {
    if (rule.form !== "number" || !rule.sigil) continue
    try {
      const template = autolinkUrl(rule, context, `${rule.sigil}${number}`)
      if (!template) continue
      const suffix = new URL(template).pathname.slice(context.repo.length + 1)
      const repo = suffix && url.pathname.endsWith(suffix) ? decodeURIComponent(url.pathname.slice(1, -suffix.length)) : context.repo
      if (REPOSITORY.test(repo) && autolinkUrl(rule, { ...context, repo }, `${rule.sigil}${number}`) === url.href) return { repo, number: Number(number), sigil: rule.sigil }
    } catch { continue }
  }
  if (requestUrl && href.slice(0, href.lastIndexOf("/")) === requestUrl.slice(0, requestUrl.lastIndexOf("/"))) {
    const sigil = rules.find(rule => rule.form === "number" && rule.kinds.includes("change_request"))?.sigil
    if (sigil) return { repo: context.repo, number: Number(number), sigil }
  }
  const parts = url.pathname.slice(1).split("/")
  const repo = parts.slice(0, -2).join("/")
  const sigil = rules.find(rule => rule.form === "number" && rule.kinds.includes("change_request"))?.sigil
  if (sigil && REPOSITORY.test(repo)) return { repo, number: Number(number), sigil }
  return null
}
