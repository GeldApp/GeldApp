export const categories = ['Groceries', 'Food & drink', 'Shopping', 'Transport', 'Home', 'Subscriptions', 'Health', 'Income', 'Transfers', 'Other'] as const;
export type Category = typeof categories[number];
export type Account = { id: string; name: string; bank: string; iban: string; balance: number; color: string; kind: 'Current account' | 'Savings' | 'Cash' };
export type Transaction = { id: string; accountId: string; merchant: string; note: string; date: string; amount: number; category: Category };
export type Budget = { id: string; category: Category; limit: number };
export type Draft = { id: string; accountId: string; recipient: string; iban: string; amount: number; reference: string };
export type Ledger = { version: 1; accounts: Account[]; transactions: Transaction[]; budgets: Budget[]; drafts: Draft[] };
export const money = (cents: number, decimals = true) => new Intl.NumberFormat('en-IE', { style: 'currency', currency: 'EUR', minimumFractionDigits: decimals ? 2 : 0, maximumFractionDigits: decimals ? 2 : 0 }).format(cents / 100);
export const today = () => new Date().toLocaleDateString('en-CA');
export function parseMoney(value: string): number {
  if (!/^-?\d+(\.\d{1,2})?$/.test(value.trim())) throw new Error('Use a number such as 42.50 (up to two decimals).');
  const amount = Math.round(Number(value) * 100);
  if (!Number.isSafeInteger(amount)) throw new Error('Amount is too large.');
  return amount;
}
export function validIban(value: string) {
  const iban = value.replace(/\s/g, '').toUpperCase();
  if (!/^[A-Z]{2}\d{2}[A-Z0-9]{11,30}$/.test(iban)) return false;
  const digits = (iban.slice(4) + iban.slice(0, 4)).replace(/[A-Z]/g, c => String(c.charCodeAt(0) - 55));
  let remainder = 0;
  for (const digit of digits) remainder = (remainder * 10 + Number(digit)) % 97;
  return remainder === 1;
}
export const MAX_LEDGER_BYTES = 30_000_000;
export const MAX_BACKUP_BYTES = 42_000_000;
export const MAX_CSV_BYTES = 15_000_000;
export const MAX_ACCOUNTS = 100;
export const MAX_TRANSACTIONS = 10_000;
export const MAX_BUDGETS = 1_000;
export const MAX_DRAFTS = 1_000;
export const MAX_TEXT_BYTES = 4_096;
export const MAX_ID_BYTES = 128;
export function utf8ByteLength(value: string, stopAt = MAX_LEDGER_BYTES): number {
  let bytes = 0;
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i);
    if (c < 0x80) bytes++;
    else if (c < 0x800) bytes += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < value.length && value.charCodeAt(i + 1) >= 0xdc00 && value.charCodeAt(i + 1) <= 0xdfff) { bytes += 4; i++; }
    else bytes += 3;
    if (bytes > stopAt) return bytes;
  }
  return bytes;
}
function bounded(value: unknown, max = MAX_TEXT_BYTES): value is string {
  if (typeof value !== 'string') return false;
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff) {
      const next = value.charCodeAt(++i);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false;
    } else if (c >= 0xdc00 && c <= 0xdfff) return false;
  }
  return utf8ByteLength(value) <= max;
}
function exactKeys(value: unknown, keys: string[]): boolean {
  return typeof value === 'object' && value !== null && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}
export function validateLedger(input: unknown): Ledger {
  const data = input as Ledger;
  if (!exactKeys(data, ['version','accounts','transactions','budgets','drafts']) || data.version !== 1 || !Array.isArray(data.accounts) || !Array.isArray(data.transactions) || !Array.isArray(data.budgets) || !Array.isArray(data.drafts)) throw new Error('This is not a valid GeldApp backup.');
  if (data.accounts.length > MAX_ACCOUNTS || data.transactions.length > MAX_TRANSACTIONS || data.budgets.length > MAX_BUDGETS || data.drafts.length > MAX_DRAFTS) throw new Error('Ledger exceeds supported collection limits.');
  const int = (v: unknown) => Number.isSafeInteger(v);
  if (data.accounts.some(a => !exactKeys(a, ['id','name','bank','iban','balance','color','kind']) || !bounded(a.id, MAX_ID_BYTES) || !bounded(a.name) || !bounded(a.bank) || !bounded(a.iban, 64) || !bounded(a.color, 64) || !int(a.balance) || !['Current account','Savings','Cash'].includes(a.kind))) throw new Error('Invalid account data.');
  const ids = new Set(data.accounts.map(a => a.id));
  if (ids.size !== data.accounts.length) throw new Error('Duplicate account IDs.');
  if (data.transactions.some(t => !exactKeys(t, ['id','accountId','merchant','note','date','amount','category']) || !bounded(t.id, MAX_ID_BYTES) || !bounded(t.accountId, MAX_ID_BYTES) || !ids.has(t.accountId) || !bounded(t.merchant) || !bounded(t.note) || !validDate(t.date) || !int(t.amount) || !categories.includes(t.category))) throw new Error('Invalid transaction data.');
  if (new Set(data.transactions.map(t=>t.id)).size !== data.transactions.length) throw new Error('Duplicate transaction IDs.');
  if (data.budgets.some(b => !exactKeys(b, ['id','category','limit']) || !bounded(b.id, MAX_ID_BYTES) || !categories.includes(b.category) || !int(b.limit) || b.limit <= 0)) throw new Error('Invalid budget data.');
  if (data.drafts.some(d => !exactKeys(d, ['id','accountId','recipient','iban','amount','reference']) || !bounded(d.id, MAX_ID_BYTES) || !bounded(d.accountId, MAX_ID_BYTES) || !ids.has(d.accountId) || !bounded(d.recipient) || !bounded(d.iban, 64) || !int(d.amount) || d.amount <= 0 || !bounded(d.reference))) throw new Error('Invalid payment draft.');
  return data;
}
export function validDate(value: unknown): value is string {
  return typeof value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(value) && !Number.isNaN(Date.parse(value)) && new Date(value).toISOString().slice(0,10) === value;
}
const escapeCsv = (s: string) => '"' + s.replaceAll('"', '""') + '"';
const prefixFormulaLikeCsvText = (s: string) => {
  // Spreadsheet applications may trim leading whitespace/control characters
  // before interpreting a cell. Prefix formula-like text before CSV quoting.
  return escapeCsv(/^[\s\p{Cc}]*[=+\-@]/u.test(s) ? `'${s}` : s);
};
export function exportCsv(transactions: Transaction[]) {
  return ['date,merchant,amount,category,note', ...transactions.map(t => [prefixFormulaLikeCsvText(t.date), prefixFormulaLikeCsvText(t.merchant), (t.amount / 100).toFixed(2), prefixFormulaLikeCsvText(t.category), prefixFormulaLikeCsvText(t.note)].join(','))].join('\r\n');
}
export function parseCsv(text: string, accountId: string): Transaction[] {
  if (utf8ByteLength(text, MAX_CSV_BYTES) > MAX_CSV_BYTES) throw new Error('CSV exceeds the 15 MB import limit.');
  const rows: string[][] = []; let row: string[] = [], field = '', quoted = false, closedQuote = false, recordStarted = false;
  const pushRow = () => {
    if (!recordStarted) return;
    if (row.length >= 5) throw new Error('CSV supports at most five columns.');
    row.push(field); field = '';
    if (rows.length >= MAX_TRANSACTIONS + 1) throw new Error('Import up to 10,000 rows at a time.');
    rows.push(row);
    row = [];
    recordStarted = false;
  };
  text = text.replace(/^\uFEFF/, '');
  for (let i=0; i<text.length; i++) {
    const c=text[i];
    if (quoted || (c!=='\n' && c!=='\r')) recordStarted = true;
    if (quoted) {
      if (c==='"') { if (text[i+1]==='"') { field+='"'; i++; } else { quoted=false; closedQuote=true; } }
      else field+=c;
    } else if (closedQuote) {
      if (c===',') { if (row.length >= 5) throw new Error('CSV supports at most five columns.'); row.push(field); field=''; closedQuote=false; }
      else if (c==='\n' || c==='\r') { if (c==='\r' && text[i+1]==='\n') i++; closedQuote=false; pushRow(); }
      else throw new Error('Malformed CSV quoting.');
    } else if (c==='"') {
      if (field.length) throw new Error('Malformed CSV quoting.');
      quoted=true;
    } else if (c===',') { if (row.length >= 5) throw new Error('CSV supports at most five columns.'); row.push(field); field=''; }
    else if (c==='\n' || c==='\r') { if (c==='\r' && text[i+1]==='\n') i++; pushRow(); }
    else field+=c;
  }
  if (quoted) throw new Error('Unclosed quote in CSV.');
  pushRow();
  const header=rows.shift()?.map(v=>v.trim().toLowerCase()) || [];
  const allowed = new Set(['date','merchant','amount','category','note']);
  if (new Set(header).size !== header.length || header.some(name => !allowed.has(name))) throw new Error('CSV has duplicate or unsupported columns.');
  for (const required of ['date','merchant','amount']) if (!header.includes(required)) throw new Error('CSV needs date, merchant, and amount columns.');
  if (rows.length === 0) throw new Error('No transactions found.');
  if (rows.some(r => r.length !== header.length)) throw new Error('CSV rows must match the header column count.');
  return rows.map((r,index) => {
    const get=(key:string)=>r[header.indexOf(key)]?.trim() || '';
    if (!validDate(get('date')) || !get('merchant')) throw new Error(`Row ${index+2}: use YYYY-MM-DD and a merchant name.`);
    const category = categories.includes(get('category') as Category) ? get('category') as Category : 'Other';
    const transaction = {id:crypto.randomUUID(), accountId, date:get('date'), merchant:get('merchant'), amount:parseMoney(get('amount')), category, note:get('note')};
    if (!bounded(transaction.merchant) || !bounded(transaction.note)) throw new Error(`Row ${index+2}: text fields exceed supported limits.`);
    return transaction;
  });
}
export function importTransactions(ledger: Ledger, incoming: Transaction[]): {ledger:Ledger; added:number} {
  validateLedger(ledger);
  if (incoming.length > MAX_TRANSACTIONS) throw new Error('Import up to 10,000 rows at a time.');
  const accountIds = new Set(ledger.accounts.map(a=>a.id));
  if (incoming.some(t => !exactKeys(t, ['id','accountId','merchant','note','date','amount','category']) || !bounded(t.id, MAX_ID_BYTES) || !bounded(t.accountId, MAX_ID_BYTES) || !accountIds.has(t.accountId) || !bounded(t.merchant) || !bounded(t.note) || !validDate(t.date) || !Number.isSafeInteger(t.amount) || !categories.includes(t.category))) throw new Error('Invalid transaction data.');
  const signature = (t:Transaction) => JSON.stringify([t.accountId,t.date,t.merchant,t.amount,t.note]);
  const seen = new Set(ledger.transactions.map(signature));
  const unique = incoming.filter(t=> { const key=signature(t); if(seen.has(key)) return false; seen.add(key); return true; });
  if (ledger.transactions.length + unique.length > MAX_TRANSACTIONS) throw new Error('Ledger exceeds the 10,000 transaction limit.');
  const result = {added:unique.length, ledger:{...ledger, transactions:[...unique,...ledger.transactions], accounts:ledger.accounts.map(a=>({...a,balance:a.balance+unique.filter(t=>t.accountId===a.id).reduce((sum,t)=>sum+t.amount,0)}))}};
  validateLedger(result.ledger);
  return result;
}
