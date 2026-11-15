import { useState } from "react";

export const DEFAULT_PAGE_SIZE = 25;

export interface CatalogProps {
  title: string;
}

export class Catalog {
  items: Map<string, number> = new Map();

  add(sku: string, units: number): number {
    const current = this.items.get(sku) ?? 0;
    this.items.set(sku, current + units);
    return current + units;
  }
}

export function CatalogView({ title }: CatalogProps) {
  const [catalog] = useState(() => buildCatalog());
  return (
    <section aria-label={title}>
      <h2>{title}</h2>
      <p>{catalog.add("a-1", DEFAULT_PAGE_SIZE)}</p>
    </section>
  );
}

export function buildCatalog(): Catalog {
  const catalog = new Catalog();
  catalog.add("a-1", DEFAULT_PAGE_SIZE);
  return catalog;
}
