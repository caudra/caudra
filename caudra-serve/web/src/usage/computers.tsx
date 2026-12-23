import { Link } from "@tanstack/react-router"

import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import { useWatchComputers } from "@/headless/use-computers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { nodeComputers, useApp } from "@/store"
import type { FleetComputer } from "@/usage/fleet"
import { formatCost, formatCount } from "@/usage/format"
import { COMPUTER_COLUMNS, COMPUTERS, COMPUTERS_DETAIL, DELETED_COMPUTER, HELD_DETAIL, paidBy, upTo } from "@/usage/text"

const MICROS = 1_000_000

/** What each computer spent on the models of the machines counted. Nothing while none did. */
export function ComputersCard({ computers, aggregate }: { computers: readonly FleetComputer[]; aggregate: boolean }) {
  if (computers.length === 0) return null
  const payers = aggregate && new Set(computers.map((row) => row.node)).size > 1
  return (
    <Card size="sm" data-testid="usage-computers">
      <CardHeader>
        <CardTitle>{COMPUTERS}</CardTitle>
        <CardDescription>{COMPUTERS_DETAIL}</CardDescription>
      </CardHeader>
      <CardContent>
        <StackTable>
          <StackHead>
            <Th numeric={false}>{COMPUTER_COLUMNS.computer}</Th>
            <Th>{COMPUTER_COLUMNS.requests}</Th>
            <Th>{COMPUTER_COLUMNS.tokens}</Th>
            <Th>{COMPUTER_COLUMNS.billed}</Th>
            <Th>{COMPUTER_COLUMNS.covered}</Th>
            <Th title={HELD_DETAIL}>{COMPUTER_COLUMNS.held}</Th>
          </StackHead>
          <StackBody>
            {computers.map((row) => (
              <StackRow key={`${row.node} ${row.host} ${row.computer}`} data-testid="usage-computer">
                <Td lead label={COMPUTER_COLUMNS.computer}>
                  <ComputerName row={row} />
                  {payers && <span className="block text-xs text-muted-foreground">{paidBy(row.nodeLabel)}</span>}
                </Td>
                <Td label={COMPUTER_COLUMNS.requests}>{formatCount(row.attempts)}</Td>
                <Td label={COMPUTER_COLUMNS.tokens}>{formatCount(row.settled.tokens)}</Td>
                <Td label={COMPUTER_COLUMNS.billed}>{formatCost((row.settled.cost_micros - row.subscription_micros) / MICROS)}</Td>
                <Td label={COMPUTER_COLUMNS.covered}>{formatCost(row.subscription_micros / MICROS)}</Td>
                <Td label={COMPUTER_COLUMNS.held}>{row.active + row.unresolved > 0 ? upTo(formatCost(row.held.cost_micros / MICROS)) : "—"}</Td>
              </StackRow>
            ))}
          </StackBody>
        </StackTable>
      </CardContent>
    </Card>
  )
}

/** The computer by its name on the machine that holds it, or by its ID while that machine does not list it. */
function ComputerName({ row: { host, computer: id } }: { row: FleetComputer }) {
  const self = useApp((state) => state.info?.node_id)
  const holder = host === self ? SELF_NODE : (host as NodeId)
  useWatchComputers(holder)
  const listing = useApp((state) => nodeComputers(state, holder).listing)
  const name = listing?.find((computer) => computer.id === id)?.name
  if (name !== undefined) return <Link to="/hub/computers/$node/$name" params={{ node: holder, name }} className="font-medium underline-offset-2 hover:underline">{name}</Link>
  return <span title={id}>{listing === null ? id : DELETED_COMPUTER}</span>
}
