import type { GraphNode, Routes } from "./schema"

export type Route = Routes["page"]["items"][number]
export type RouteStep = Route["steps"][number]
export type RouteLength = { hops: number; total: number; routes: Route[] }

/** The routes of `routes` grouped by length, shortest first, with the count of every length. */
export function byLength(routes: Routes): RouteLength[] {
  return routes.lengths.map(({ hops, total }) => ({ hops, total, routes: routes.page.items.filter(route => route.steps.length === hops) }))
}

/** Every id a route names: its objects, then its links. */
export function routeIds(route: Route): string[] {
  return [...route.nodes.map(node => node.id), ...route.steps.map(step => step.link)]
}

/** The node of `route` with id `id`. */
export function routeNode(route: Route, id: string): GraphNode | undefined {
  return route.nodes.find(node => node.id === id)
}
