import { isTauri, invoke } from '@tauri-apps/api/core';
import { validateLedger, type Ledger } from './domain';

const key='geldapp.ledger.v1';
export type BiometricSigningEntitlements={application_identifier:boolean;keychain_access_groups:boolean;application_groups:boolean};
export type VaultStatus={vault_exists:boolean;unlocked:boolean;generation:number;session_active:boolean;lock_reason:string|null;legacy_files:string[];biometric_enabled:boolean;biometric_available:boolean;biometric_supported:boolean;biometric_signing_entitlements:BiometricSigningEntitlements|null;previous_vault_exists:boolean;browser_preview?:boolean};
export type VaultSessionSnapshot={generation:number;session_active:boolean;unlocked:boolean;lock_reason:string|null};

export async function getVaultStatus():Promise<VaultStatus> {
  if(isTauri()) return invoke<VaultStatus>('vault_status');
  return {vault_exists:!!localStorage.getItem(key),unlocked:true,generation:0,session_active:true,lock_reason:null,legacy_files:[],biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false,browser_preview:true};
}
export async function getVaultSessionSnapshot():Promise<VaultSessionSnapshot> {
  return invoke<VaultSessionSnapshot>('vault_session_snapshot');
}
export async function loadLedger(generation:number):Promise<Ledger|null> {
  const raw = isTauri() ? await invoke<string|null>('load_ledger',{generation}) : localStorage.getItem(key);
  return raw ? validateLedger(JSON.parse(raw)) : null;
}
export async function saveLedger(ledger:Ledger,generation:number) {
  const data=JSON.stringify(ledger);
  if(isTauri()) await invoke('save_ledger',{data,generation}); else localStorage.setItem(key,data);
}
export async function setupVault(passphrase:string,ledger:Ledger,generation:number) {
  if(!isTauri()) { localStorage.setItem(key,JSON.stringify(ledger)); return; }
  await invoke('setup_vault',{passphrase,data:JSON.stringify(ledger),generation});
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
  if(password.length<12) throw new Error('Use a passphrase with at least 12 characters.');
  const salt=crypto.getRandomValues(new Uint8Array(16)); const iv=crypto.getRandomValues(new Uint8Array(12));
  const key=await derive(password,salt,['encrypt']);
  const ciphertext=await crypto.subtle.encrypt({name:'AES-GCM',iv},key,new TextEncoder().encode(JSON.stringify(ledger)));
  return JSON.stringify({format:'geldapp-encrypted',version:1,kdf:'PBKDF2-SHA256',iterations:600000,salt:base64(salt),iv:base64(iv),ciphertext:base64(new Uint8Array(ciphertext))});
}
export async function decryptBackup(raw:string,password:string) {
  const data=JSON.parse(raw);
  if(data.format!=='geldapp-encrypted'||data.version!==1||data.kdf!=='PBKDF2-SHA256'||data.iterations!==600000) throw new Error('Unsupported encrypted backup.');
  try {
    const salt=unbase64(data.salt),iv=unbase64(data.iv);
    if(salt.length!==16||iv.length!==12) throw new Error();
    const key=await derive(password,salt,['decrypt']);
    const decrypted=await crypto.subtle.decrypt({name:'AES-GCM',iv},key,unbase64(data.ciphertext));
    return validateLedger(JSON.parse(new TextDecoder().decode(decrypted)));
  } catch { throw new Error('Could not unlock backup. Check your passphrase and file.'); }
}
