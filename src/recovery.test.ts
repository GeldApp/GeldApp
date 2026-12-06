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
  await expect(decryptBackup(encrypted,password)).rejects.toThrow('Backup authenticated');
 });
 it('extracts authenticated duplicate-key backups but never restores them',async()=>{
  const raw=JSON.stringify(demoLedger()).replace('"accounts":','"accounts":[],"accounts":');
  const password='a recovery passphrase';const encrypted=await encryptRecoveryBackup(raw,password);
  expect(await decryptRecoveryBackup(encrypted,password)).toBe(raw);
  await expect(decryptBackup(encrypted,password)).rejects.toThrow('recovery extractor');
 });
 it('preserves malformed authenticated data without accepting it as a new ledger',async()=>{
  const raw='{malformed legacy data';const password='a recovery passphrase';
  const encrypted=await encryptRecoveryBackup(raw,password);
  expect(encrypted).not.toContain(raw);
  expect(await decryptRecoveryBackup(encrypted,password)).toBe(raw);
  await expect(decryptBackup(encrypted,password)).rejects.toThrow();
 });
 it('rejects duplicate envelope keys before deriving a key',async()=>{
  const raw='{"format":"geldapp-encrypted","format":"geldapp-encrypted","version":1,"kdf":"PBKDF2-SHA256","iterations":600000}';
  await expect(decryptRecoveryBackup(raw,'unused')).rejects.toThrow('Duplicate JSON object key');
 });
 it('rejects positional and extra envelope fields before authentication',async()=>{
  const raw=await encryptRecoveryBackup('legacy','a recovery passphrase');
  const envelope=JSON.parse(raw);
  for(const invalid of [{...envelope,extra:true},Object.values(envelope),(({salt,...rest})=>rest)(envelope)])
   await expect(decryptRecoveryBackup(JSON.stringify(invalid),'wrong password')).rejects.toThrow('Unsupported encrypted backup');
  expect(await decryptRecoveryBackup(raw,'a recovery passphrase')).toBe('legacy');
 });
 it('rejects authenticated backup plaintext containing invalid UTF-8',async()=>{
  const password='a recovery passphrase';const salt=crypto.getRandomValues(new Uint8Array(16));const iv=crypto.getRandomValues(new Uint8Array(12));
  const material=await crypto.subtle.importKey('raw',new TextEncoder().encode(password),'PBKDF2',false,['deriveKey']);
  const key=await crypto.subtle.deriveKey({name:'PBKDF2',salt,iterations:600000,hash:'SHA-256'},material,{name:'AES-GCM',length:256},false,['encrypt']);
  const bytes=new TextEncoder().encode(JSON.stringify(demoLedger()).replace('"REWE"','"REW?"'));bytes[bytes.indexOf(63)]=0xff;
  const ciphertext=await crypto.subtle.encrypt({name:'AES-GCM',iv},key,bytes);
  const b64=(value:Uint8Array)=>btoa(Array.from(value,c=>String.fromCharCode(c)).join(''));
  const raw=JSON.stringify({format:'geldapp-encrypted',version:1,kdf:'PBKDF2-SHA256',iterations:600000,salt:b64(salt),iv:b64(iv),ciphertext:b64(new Uint8Array(ciphertext))});
  await expect(decryptRecoveryBackup(raw,password)).rejects.toThrow('Could not unlock backup');
  await expect(decryptBackup(raw,password)).rejects.toThrow('Could not unlock backup');
 });
});
