import { describe, it, expect } from 'vitest';
import { MAX_BACKUP_BYTES, MAX_CSV_BYTES, MAX_TRANSACTIONS, parseMoney, validIban, parseCsv, exportCsv, importTransactions, validateLedger } from './domain';
import type { Transaction } from './domain';
import { demoLedger } from './demo';
import { encryptBackup, decryptBackup } from './storage';

describe('money and account validation',()=>{
 it('keeps exact minor units and rejects ambiguous amounts',()=>{expect(parseMoney('19.99')).toBe(1999);expect(parseMoney('-0.01')).toBe(-1);expect(()=>parseMoney('1,200')).toThrow();expect(()=>parseMoney('0.001')).toThrow();});
 it('checks IBAN checksum',()=>{expect(validIban('DE89 3704 0044 0532 0130 00')).toBe(true);expect(validIban('DE88 3704 0044 0532 0130 00')).toBe(false);});
});
describe('CSV import',()=>{
 it('round-trips commas, quotes, line breaks and Unicode',()=>{const tx={...demoLedger().transactions[0],merchant:'Café, "North"',note:'hello\nworld'};const result=parseCsv(exportCsv([tx]),tx.accountId);expect(result[0]).toMatchObject({merchant:tx.merchant,note:tx.note,amount:tx.amount,date:tx.date,category:tx.category});});
 it('prefixes formula-like text fields and keeps signed amounts numeric',()=>{
  const tx:Transaction={...demoLedger().transactions[0],merchant:'  =1+1',category:'\t+SUM(1,1)' as unknown as Transaction['category'],note:'\u0000@SUM("A",1)',amount:-1234};
  const csv=exportCsv([tx]);
  expect(csv).toContain('"\'  =1+1"');
  expect(csv).toContain('"\'\t+SUM(1,1)"');
  expect(csv).toContain('"\'\u0000@SUM(""A"",1)"');
  expect(csv.split('\r\n')[1]).toContain(',-12.34,');
  expect(exportCsv([{...tx,merchant:' -1+1'}])).toContain('"\' -1+1"');
  const imported=parseCsv(csv,tx.accountId)[0];
  expect(imported).toMatchObject({merchant:"'  =1+1",category:'Other',note:"'\u0000@SUM(\"A\",1)",amount:-1234});
 });
 it('deduplicates imports and updates only matching account balance',()=>{const ledger=demoLedger();const tx=parseCsv('date,merchant,amount\n2026-11-15,New merchant,-12.34','n26');const first=importTransactions(ledger,[...tx,...tx]);expect(first.added).toBe(1);expect(first.ledger.accounts[0].balance).toBe(ledger.accounts[0].balance-1234);expect(first.ledger.accounts[1]).toEqual(ledger.accounts[1]);expect(importTransactions(first.ledger,tx).added).toBe(0);});
 it('rejects CSV size, row, duplicate-header and inconsistent-width violations',()=>{
  expect(()=>parseCsv('x'.repeat(MAX_CSV_BYTES+1),'n26')).toThrow('15 MB');
  const rows=['date,merchant,amount',...Array.from({length:MAX_TRANSACTIONS+1},(_,i)=>`2026-11-15,shop${i},1`)].join('\n');
  expect(()=>parseCsv(rows,'n26')).toThrow('10,000');
  expect(()=>parseCsv('date,merchant,amount,amount\n2026-11-15,Shop,1,2','n26')).toThrow('duplicate');
  expect(()=>parseCsv('date,merchant,amount\n2026-11-15,Shop,1,extra','n26')).toThrow('column count');
  expect(()=>parseCsv('date,merchant,amount,category,note,extra\n2026-11-15,Shop,1,Other,,x','n26')).toThrow('five columns');
 });
 it('skips only physical blank lines, preserving newlines inside quoted fields',()=>{
  const csv='\uFEFF\r\n\ndate,merchant,amount,note\r\n\r\n2026-01-01,Test,1,"first\n\nlast"\n\n2026-01-02,Other,2,ok\r\n\r\n';
  expect(parseCsv(csv,'n26').map(({date,merchant,amount,note})=>({date,merchant,amount,note}))).toEqual([
   {date:'2026-01-01',merchant:'Test',amount:100,note:'first\n\nlast'},
   {date:'2026-01-02',merchant:'Other',amount:200,note:'ok'},
  ]);
 });
 it('validates delimiter-only and quoted-empty records instead of discarding them',()=>{
  const header='date,merchant,amount\n', valid='2026-01-01,Test,1';
  for (const record of [',,','"","",""']) {
   expect(()=>parseCsv(`${header}${record}\n${valid}`,'n26')).toThrow('Row 2:');
   expect(()=>parseCsv(`${header}${valid}\n${record}`,'n26')).toThrow('Row 3:');
  }
  for (const record of [',','""']) {
   expect(()=>parseCsv(`${header}${record}\n${valid}`,'n26')).toThrow('column count');
   expect(()=>parseCsv(`${header}${valid}\n${record}`,'n26')).toThrow('column count');
  }
  expect(()=>parseCsv(`${header}2026-01-01,Test,`,'n26')).toThrow();
 });
 it('counts empty records but not physical blank lines toward the row limit',()=>{
  const header='date,merchant,amount\n', valid='2026-01-01,Test,1\n';
  expect(parseCsv(header+valid.repeat(MAX_TRANSACTIONS)+'\n\r\n','n26')).toHaveLength(MAX_TRANSACTIONS);
  for (const record of [',,','"","",""']) {
   expect(()=>parseCsv(header+valid.repeat(MAX_TRANSACTIONS)+record,'n26')).toThrow('10,000');
  }
 });
 it('rejects oversized encrypted backup input before decoding',async()=>{
  await expect(decryptBackup(' '.repeat(MAX_BACKUP_BYTES+1),'unused')).rejects.toThrow('42 MB');
 });
 it('rejects oversized ledger schemas and import overflow before returning changes',()=>{
  const oversized=demoLedger();
  oversized.transactions=Array.from({length:MAX_TRANSACTIONS+1},(_,i)=>({...demoLedger().transactions[0],id:`tx-${i}`}));
  expect(()=>validateLedger(oversized)).toThrow('collection limits');
  const ledger=demoLedger();
  ledger.transactions=Array.from({length:MAX_TRANSACTIONS},(_,i)=>({...ledger.transactions[0],id:`existing-${i}`}));
  expect(()=>importTransactions(ledger,parseCsv('date,merchant,amount\n2026-11-15,new,1','n26'))).toThrow('transaction limit');
  const longText=demoLedger();longText.transactions[0].note='é'.repeat(2_049);
  expect(()=>validateLedger(longText)).toThrow();
 });
 it('rejects invalid calendar dates and malformed CSV',()=>{expect(()=>parseCsv('date,merchant,amount\n2026-02-30,Test,1','n26')).toThrow();expect(()=>parseCsv('date,merchant,amount\n2026-01-01,"bad,1','n26')).toThrow();});
 it('rejects orphan transaction data and fractional minor units',()=>{const data=demoLedger();data.transactions[0].accountId='missing';expect(()=>validateLedger(data)).toThrow();const other=demoLedger();other.accounts[0].balance=.5;expect(()=>validateLedger(other)).toThrow();});
 it('rejects unknown fields at every schema level, including duplicate imports',()=>{
  const ledger=demoLedger();
  ledger.drafts.push({id:'draft',accountId:ledger.accounts[0].id,recipient:'Recipient',iban:'',amount:1,reference:''});
  for(const item of [ledger,ledger.accounts[0],ledger.transactions[0],ledger.budgets[0],ledger.drafts[0]]) {
   Object.assign(item,{extra:{nested:'x'.repeat(5000)}});
   expect(()=>validateLedger(ledger)).toThrow();
   delete (item as unknown as Record<string,unknown>).extra;
  }
  const duplicateWithExtra={...ledger.transactions[0],extra:'hidden'};
  expect(()=>importTransactions(ledger,[duplicateWithExtra])).toThrow();
 });
 it('rejects lone surrogates in text fields while allowing valid Unicode pairs',()=>{
  const ledger=demoLedger();
  ledger.drafts.push({id:'draft',accountId:ledger.accounts[0].id,recipient:'Recipient',iban:'',amount:1,reference:''});
  for(const [object,fields] of [[ledger.accounts[0],['id','name','bank','iban','color','kind']],[ledger.transactions[0],['id','accountId','merchant','note','date','category']],[ledger.budgets[0],['id','category']],[ledger.drafts[0],['id','accountId','recipient','iban','reference']]] as [object,string[]][]) {
   for(const field of fields) for(const invalid of ['\ud800','\udc00','a\ud800b']) {
    const target=object as Record<string,unknown>,original=target[field];target[field]=invalid;
    expect(()=>validateLedger(ledger)).toThrow();target[field]=original;
   }
  }
  ledger.transactions[0].note='Valid 😀';expect(validateLedger(ledger)).toBe(ledger);
  expect(()=>parseCsv('date,merchant,amount,note\n2026-01-01,Shop,1,\ud800','n26')).toThrow();
 });
});
describe('encrypted backup',()=>{
 it('round-trips a ledger with random salt and IV',async()=>{const ledger=demoLedger();const password='a strong test passphrase';const one=await encryptBackup(ledger,password),two=await encryptBackup(ledger,password);expect(one).not.toEqual(two);expect(one).not.toContain('REWE');expect(await decryptBackup(one,password)).toEqual(ledger);});
 it('rejects a wrong key and tampered ciphertext',async()=>{const raw=await encryptBackup(demoLedger(),'a strong test passphrase');await expect(decryptBackup(raw,'wrong password')).rejects.toThrow('Could not unlock');const envelope=JSON.parse(raw);envelope.ciphertext=(envelope.ciphertext[0]==='A'?'B':'A')+envelope.ciphertext.slice(1);await expect(decryptBackup(JSON.stringify(envelope),'a strong test passphrase')).rejects.toThrow();});
});
