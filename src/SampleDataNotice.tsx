import type { Ledger } from './domain';
import { mayContainSampleData } from './demo';

export function SampleDataNotice({ ledger }: { ledger: Ledger }) {
  return mayContainSampleData(ledger)
    ? <div className="sample-banner">This workspace contains details matching the GeldApp sample ledger. Real records can match too; check balances and transactions before relying on them.</div>
    : <div className="sample-banner">GeldApp adds sample data to new workspaces. This workspace may still contain sample data, including edited or imported records. Check accounts and transactions before relying on them.</div>;
}
