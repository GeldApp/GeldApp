import { describe, expect, it } from 'vitest';
import { demoLedger } from './demo';
import { MAX_TEXT_BYTES } from './domain';
import { decryptBackup, decryptRecoveryBackup, encryptBackup, encryptRecoveryBackup } from './storage';

describe('encrypted recovery copies',()=>{
 it('preserves legacy data for authenticated extraction without accepting it as a new ledger',async()=>{
  const ledger=demoLedger();ledger.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);const raw=JSON.stringify(ledger);const password='a recovery passphrase';
  await expect(encryptBackup(ledger,password)).rejects.toThrow();
  const encrypted=await encryptRecoveryBackup(raw,password);
  expect(encrypted).not.toContain(ledger.transactions[0].note);
  expect(await decryptRecoveryBackup(encrypted,password)).toBe(raw);
  await expect(decryptRecoveryBackup(encrypted,'incorrect password')).rejects.toThrow();
  await expect(decryptBackup(encrypted,password)).rejects.toThrow();
 });
});
