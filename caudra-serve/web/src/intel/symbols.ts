import type { DocumentSymbol, Position } from "@/intel/schema"
import { comparePosition } from "./problems"

export function flattenSymbols(symbols: DocumentSymbol[], depth = 0): { symbol: DocumentSymbol; depth: number }[] {
  return symbols.flatMap(symbol => [{ symbol, depth }, ...flattenSymbols(symbol.children, depth + 1)])
}

export function enclosingSymbols(symbols: DocumentSymbol[], position: Position): DocumentSymbol[] {
  const symbol = symbols.find(symbol => comparePosition(symbol.range.start, position) <= 0 && comparePosition(position, symbol.range.end) < 0)
  return symbol ? [symbol, ...enclosingSymbols(symbol.children, position)] : []
}
