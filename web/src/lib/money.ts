/** Cost rows of several accounts: currencies are never added together. */
export interface CostRow {
  account_type?: string | null
  total_cost: number
  currency: string
  error?: string | null
}

/** Free and trial tenancies are not charged: what they use comes off the trial credit. */
export const isCharged = (u: CostRow) => !u.error && u.total_cost > 0 && u.account_type !== 'FREE' && u.account_type !== 'TRIAL'
export const isCredit = (u: CostRow) => !u.error && u.total_cost > 0 && !isCharged(u)

export function byCurrency(rows: CostRow[]): [string, number][] {
  const m = new Map<string, number>()
  for (const r of rows) m.set(r.currency, (m.get(r.currency) ?? 0) + r.total_cost)
  return [...m.entries()].sort((a, b) => b[1] - a[1])
}
export const moneyText = (sums: [string, number][]) => sums.map(([c, n]) => `${n.toFixed(2)} ${c}`.trim()).join(' + ')
