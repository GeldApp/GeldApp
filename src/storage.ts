import { isTauri, invoke } from '@tauri-apps/api/core';
import { MAX_BACKUP_BYTES, MAX_LEDGER_BYTES, utf8ByteLength, validateLedger, type Ledger } from './domain';
import { parseStrictJson } from './strict-json';

const key='geldapp.ledger.v1';
export type BiometricSigningEntitlements={application_identifier:boolean;keychain_access_groups:boolean;application_groups:boolean};
export type VaultStatus={vault_exists:boolean;unlocked:boolean;generation:number;session_active:boolean;lock_reason:string|null;legacy_files:string[];legacy_directory?:string;biometric_enabled:boolean;biometric_available:boolean;biometric_supported:boolean;biometric_signing_entitlements:BiometricSigningEntitlements|null;previous_vault_exists:boolean;browser_preview?:boolean};
export type VaultSessionSnapshot={generation:number;session_active:boolean;unlocked:boolean;lock_reason:string|null};

export async function getVaultStatus():Promise<VaultStatus> {
  if(isTauri()) return invoke<VaultStatus>('vault_status');
  return {vault_exists:!!localStorage.getItem(key),unlocked:true,generation:0,session_active:true,lock_reason:null,legacy_files:[],biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false,browser_preview:true};
}
export async function getVaultSessionSnapshot():Promise<VaultSessionSnapshot> {
  return invoke<VaultSessionSnapshot>('vault_session_snapshot');
}
export class LedgerRecoveryRequired extends Error {
  constructor(public readonly raw:string) {
    super('This existing vault exceeds the current ledger limits.');
  }
}
export function serializeLedger(ledger:Ledger) {
  const data=JSON.stringify(validateLedger(ledger));
  if(utf8ByteLength(data) > MAX_LEDGER_BYTES) throw new Error('Ledger exceeds 30 MB.');
  return data;
}
export async function loadLedger(generation:number):Promise<Ledger|null> {
  const native=isTauri();
  const raw = native ? await invoke<string|null>('load_ledger',{generation}) : localStorage.getItem(key);
  if(raw===null) return null;
  if(utf8ByteLength(raw) > MAX_LEDGER_BYTES) {
    if(!native) throw new LedgerRecoveryRequired(raw);
    throw new Error('Stored ledger exceeds 30 MB.');
  }
  try { return validateLedger(JSON.parse(raw)); }
  catch { throw new LedgerRecoveryRequired(raw); }
}
async function withBrowserLedgerLock<T>(work:()=>T):Promise<T> {
  if(!navigator.locks)throw new Error('Browser storage locking is unavailable. Your data has not been changed.');
  return navigator.locks.request('geldapp.ledger.v1',work);
}
export async function saveLedger(ledger:Ledger,generation:number) {
  const data=serializeLedger(ledger);
  if(isTauri()) await invoke('save_ledger',{data,generation}); else await withBrowserLedgerLock(()=>localStorage.setItem(key,data));
}
export async function restoreBrowserLedger(ledger:Ledger,expected:string) {
  const data=serializeLedger(ledger);
  await withBrowserLedgerLock(()=>{
    if(localStorage.getItem(key)!==expected)throw new Error('Browser data changed in another tab. Reload and review it before restoring.');
    localStorage.setItem(key,data);
  });
}
export function errorMessage(error:unknown) {
  return error instanceof Error ? error.message : typeof error==='string' ? error : 'An unexpected error occurred.';
}
export async function setupVault(passphrase:string,ledger:Ledger,generation:number) {
  const data=serializeLedger(ledger);
  if(!isTauri()) { localStorage.setItem(key,data); return; }
  await invoke('setup_vault',{passphrase,data,generation});
}
export async function migrateLegacyVault(passphrase:string,source:string,generation:number) {
  await invoke('migrate_legacy_vault',{passphrase,source,generation});
}
export async function unlockVault(passphrase:string,generation:number) { await invoke('unlock_vault',{passphrase,generation}); }
export async function unlockBiometric(generation:number) { await invoke('unlock_biometric',{generation}); }
export async function recoverPreviousVault(passphrase:string,generation:number) { await invoke('recover_previous_vault',{passphrase,generation}); }
export async function lockVault(generation:number) { if(isTauri()) await invoke('lock_vault',{generation}); }
export async function setVaultBiometric(enabled:boolean,generation:number) { await invoke('set_vault_biometric',{enabled,generation}); }
export async function vaultActivity(generation:number) { if(isTauri()) await invoke('vault_activity',{generation}); }

export async function readUtf8File(file:File) {
  const bytes=await file.arrayBuffer();
  try { return new TextDecoder('utf-8',{fatal:true}).decode(bytes); }
  catch { throw new Error('File is not valid UTF-8.'); }
}

export function download(name:string, data:string, type='application/json') {
  const url=URL.createObjectURL(new Blob([data],{type}));
  const a=document.createElement('a'); a.href=url; a.download=name; a.click(); setTimeout(()=>URL.revokeObjectURL(url),1000);
}
function base64(bytes:Uint8Array) { return btoa(Array.from(bytes,c=>String.fromCharCode(c)).join('')); }
function unbase64(value:string) { return Uint8Array.from(atob(value),c=>c.charCodeAt(0)); }
async function derive(password:string,salt:Uint8Array, usages:KeyUsage[]) {
  const material=await crypto.subtle.importKey('raw',new TextEncoder().encode(password),'PBKDF2',false,['deriveKey']);
  const saltBuffer: ArrayBuffer = new ArrayBuffer(salt.byteLength);
  new Uint8Array(saltBuffer).set(salt);
  return crypto.subtle.deriveKey({name:'PBKDF2',salt:saltBuffer,iterations:600000,hash:'SHA-256'},material,{name:'AES-GCM',length:256},false,usages);
}
export async function encryptBackup(ledger:Ledger,password:string) {
  return encryptRecoveryBackup(serializeLedger(ledger),password);
}
export async function encryptRecoveryBackup(data:string,password:string) {
  if(utf8ByteLength(data) > MAX_LEDGER_BYTES) throw new Error('Ledger exceeds 30 MB.');
  if(password.length<12) throw new Error('Use a passphrase with at least 12 characters.');
  const salt=crypto.getRandomValues(new Uint8Array(16)); const iv=crypto.getRandomValues(new Uint8Array(12));
  const key=await derive(password,salt,['encrypt']);
  const ciphertext=await crypto.subtle.encrypt({name:'AES-GCM',iv},key,new TextEncoder().encode(data));
  return JSON.stringify({format:'geldapp-encrypted',version:1,kdf:'PBKDF2-SHA256',iterations:600000,salt:base64(salt),iv:base64(iv),ciphertext:base64(new Uint8Array(ciphertext))});
}
export async function decryptRecoveryBackup(raw:string,password:string) {
  if(utf8ByteLength(raw, MAX_BACKUP_BYTES) > MAX_BACKUP_BYTES) throw new Error('Encrypted backup exceeds 42 MB.');
  const data=parseStrictJson(raw) as Record<string,unknown>;
  if(!data||typeof data!=='object'||Array.isArray(data)||Object.keys(data).length!==7||data.format!=='geldapp-encrypted'||data.version!==1||data.kdf!=='PBKDF2-SHA256'||data.iterations!==600000||typeof data.salt!=='string'||typeof data.iv!=='string'||typeof data.ciphertext!=='string') throw new Error('Unsupported encrypted backup.');
  try {
    const salt=unbase64(data.salt),iv=unbase64(data.iv);
    if(salt.length!==16||iv.length!==12) throw new Error();
    const key=await derive(password,salt,['decrypt']);
    const decrypted=await crypto.subtle.decrypt({name:'AES-GCM',iv},key,unbase64(data.ciphertext));
    return new TextDecoder('utf-8',{fatal:true}).decode(decrypted);
  } catch { throw new Error('Could not unlock backup. Check your passphrase and file.'); }
}
export async function decryptBackup(raw:string,password:string) {
  const data=await decryptRecoveryBackup(raw,password);
  if(utf8ByteLength(data)>MAX_LEDGER_BYTES)throw new Error('Ledger exceeds 30 MB. Extract a recovery copy to correct it.');
  try { return validateLedger(parseStrictJson(data)); }
  catch { throw new Error('Backup authenticated, but its ledger does not meet current validation rules. Lock the vault and use the recovery extractor to correct a copy.'); }
}
