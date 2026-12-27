import { useRouter } from "@tanstack/react-router"

import type { GroupId } from "@/center/model"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { onFleetPage, useLeaveFleet, useShowPanel, type AppRouter } from "#web/router"
import { spaceAddress, usePageAddress } from "#web/spaces/space-pages"

export const COMPUTERS_PATH = "/hub/computers"

export const TEMPLATES_TAB = "templates"
export const FIREWALLS_TAB = "firewalls"
const TABS = [TEMPLATES_TAB, FIREWALLS_TAB] as const

/** What the Computers page's address keeps: whether it shows templates or firewalls, whether the dialog that makes a
 * new computer or template, or the sheet that starts a disposable computer, is open, the machine that dialog starts on,
 * and the hub firewall profile being edited. */
export interface ComputersSearch {
  create?: true
  node?: NodeId
  disposable?: true
  tab?: (typeof TABS)[number]
  profile?: string
}

function flag(value: unknown): boolean {
  return value === true || value === "true"
}

export function computersSearch(search: Record<string, unknown>): ComputersSearch {
  const tab = TABS.find((candidate) => candidate === search.tab)
  const node = nodeIdSchema.safeParse(search.node)
  return {
    ...(flag(search.create) ? { create: true, ...(node.success && { node: node.data }) } : {}),
    ...(flag(search.disposable) ? { disposable: true } : {}),
    ...(tab ? { tab } : {}),
    ...(tab === FIREWALLS_TAB && typeof search.profile === "string" && search.profile !== "" ? { profile: search.profile } : {}),
  }
}

/** Opens hub firewall profile `id` on the Firewalls tab, from a component that may render outside the router, where it
 * does nothing. */
export function useEditOnHub(): (id: string) => void {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (id) => void router?.navigate({ to: COMPUTERS_PATH, search: { tab: FIREWALLS_TAB, profile: id } })
}

/** Shows template `template` of `node`, from a component that may render outside the router, where it does nothing. */
export function useOpenTemplate(): (node: NodeId, template: string) => void {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (node, template) => void router?.navigate({ to: "/hub/computers/$node/templates/$template", params: { node, template } })
}

/** Shows the Templates tab, from a component that may render outside the router, where it does nothing. */
export function useShowTemplates(): () => void {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return () => void router?.navigate({ to: COMPUTERS_PATH, search: { tab: TEMPLATES_TAB } })
}

/** Shows the Computers page with the dialog that makes a computer or template open, on machine `node` when given, from
 * a component that may render outside the router, as in its own tests, where it does nothing. The computers of a space
 * stay open. */
function useCreate(tab?: typeof TEMPLATES_TAB): (node?: NodeId) => void {
  const page = usePageAddress("computers")
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (node) => {
    if (!router) return
    const address = spaceAddress(router.latestLocation.pathname)
    const listed = address?.page?.id === "computers" && address.list
    void router.navigate({ to: listed ? "." : tab ? COMPUTERS_PATH : page, search: { ...(tab && { tab }), create: true, ...(node && { node }) }, replace: listed })
  }
}

export function useNewComputer(): (node?: NodeId) => void {
  return useCreate()
}

export function useNewTemplate(): (node?: NodeId) => void {
  return useCreate(TEMPLATES_TAB)
}

/** Shows the Computers page with the Start disposable sheet open, from a component that may render outside the router,
 * where it does nothing. */
export function useStartDisposable(): () => void {
  const page = usePageAddress("computers")
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return () => void router?.navigate({ to: page, search: { disposable: true } })
}

/** Shows the Computers page, from a component that may render outside the router, where it does nothing. */
export function useShowComputers(): () => void {
  const page = usePageAddress("computers")
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return () => void router?.navigate({ to: page })
}

/** Leaves a server page for the workspace to show a terminal or desktop tab, in the center panel on a phone, whose
 * workspace may have been showing another. */
export function useShowCenterTab(): () => void {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  const leave = useLeaveFleet()
  const showPanel = useShowPanel()
  const phone = usePhoneLayout()
  return () => {
    if (!router || !onFleetPage(router, router.latestLocation.pathname)) return
    if (phone) showPanel("chat")
    else leave()
  }
}

/** Opens computer `name`'s desktop in a focused tab, shown as [`useShowCenterTab`] shows it. */
export function useOpenComputerDesktop(): (node: NodeId, name: string) => void {
  const open = useApp((state) => state.openCenterTab)
  const show = useShowCenterTab()
  return (node, name) => {
    open({ kind: "computer", node, name }, { focus: true })
    show()
  }
}

/** Opens a root shell in draft `name` in a focused tab, shown as [`useShowCenterTab`] shows it, and answers why it did
 * not open. */
export function useOpenAdminTerminal(): (node: NodeId, name: string) => Promise<string | null> {
  const open = useApp((state) => state.openAdminTerminal)
  const show = useShowCenterTab()
  return async (node, name) => {
    const opened = await open(node, name)
    if (isComputerRefusal(opened)) return opened.error
    show()
    return null
  }
}

/** Opens a terminal in computer `name` in a focused tab, shown as [`useShowCenterTab`] shows it, and answers why
 * it did not open. */
export function useOpenComputerTerminal(): (node: NodeId, name: string, group?: GroupId) => Promise<string | null> {
  const open = useApp((state) => state.openComputerTerminal)
  const show = useShowCenterTab()
  return async (node, name, group) => {
    const opened = await open(node, name, group)
    if (isComputerRefusal(opened)) return opened.error
    show()
    return null
  }
}
