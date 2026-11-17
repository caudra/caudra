/** A count as one exact figure under its name. */
export interface CountFact {
  label: string
  value: string
}

/** What a row's details say: facts under their names, then sentences. */
export interface RowFacts {
  facts: readonly CountFact[]
  notes?: readonly string[]
}
