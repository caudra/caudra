import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from "react"
import type { Options } from "react-markdown"
import { LINK_STYLE, MarkdownLink, MarkdownPlugins } from "#web/chat/markdown"
import { createMediaResolver, MediaResolver } from "#web/media/remote"
import { useApp } from "@/store"
import { connectionForHost, descriptorForHost, sameHost } from "@/integrations/connection"
import type { Capabilities, Repo, RequestRef } from "@/integrations/schema"
import { autolinkUrl, numberedLink, rehypeAutolinks } from "./autolinks"
import { useOpenChangeRequest } from "./change-requests/open"

export const IntegrationContent = createContext<{ repo: Repo; capabilities?: Capabilities; requestUrl?: string } | null>(null)

export function IntegrationContentProvider({ host, repo, capabilities, requestUrl, children }: Repo & { capabilities?: Capabilities; requestUrl?: string; children: ReactNode }) {
  const value = useMemo(() => ({ repo: { host, repo }, capabilities, requestUrl }), [host, repo, capabilities, requestUrl])
  const resolver = useMemo(() => capabilities?.media ? createMediaResolver({ kind: "integration", host, repo }, { base: `https://${host}/${repo}/` }) : null, [host, repo, capabilities?.media])
  const plugins = useMemo<NonNullable<Options["rehypePlugins"]>>(() => capabilities?.autolinks.length ? [rehypeAutolinks({ host, repo }, capabilities.autolinks)] : [], [host, repo, capabilities?.autolinks])
  return <IntegrationContent value={value}><MediaResolver value={resolver}><MarkdownPlugins value={plugins}><MarkdownLink value={IntegrationLink}>{children}</MarkdownLink></MarkdownPlugins></MediaResolver></IntegrationContent>
}

function IntegrationLink({ href, children }: { href: string; children: ReactNode }) {
  const context = useContext(IntegrationContent)
  const client = useApp(state => state.integrationsClient)
  const catalog = useApp(state => state.integrations)
  const open = useOpenChangeRequest()
  const [request, setRequest] = useState<{ href: string; ref: RequestRef } | null>(null)
  useEffect(() => {
    let live = true
    setRequest(null)
    if (!context) return
    let url: URL
    try { url = new URL(href) } catch { return }
    if (!connectionForHost(catalog, url.host)) return
    const rules = (sameHost(context.repo.host, url.host) ? context.capabilities : descriptorForHost(catalog, url.host)?.capabilities)?.autolinks ?? []
    const target = numberedLink(url.href, { host: url.host, repo: context.repo.repo }, rules, context.requestUrl)
    if (target) void client.references({ host: url.host, repo: target.repo }, target.sigil, String(target.number)).then(result => {
      const ref = { host: url.host, repo: target.repo, number: target.number }
      const alias = rules.some(rule => autolinkUrl(rule, ref, `${target.sigil}${target.number}`) === url.href)
      if (live && result.items.some(item => item.number === target.number && item.kind === "change_request" && (item.url === url.href || alias))) setRequest({ href, ref })
    }, () => {})
    return () => { live = false }
  }, [href, context, client, catalog])
  return <a href={href} target="_blank" rel="noopener noreferrer" className={LINK_STYLE} onClick={event => {
    if (request?.href === href && connectionForHost(catalog, request.ref.host) && event.button === 0 && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) { event.preventDefault(); open(request.ref) }
  }}>{children}</a>
}
