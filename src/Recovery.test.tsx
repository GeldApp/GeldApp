// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Recovery } from './Recovery';
import { VaultGate } from './Vault';
import * as storage from './storage';

let host: HTMLDivElement;
let root: Root;
const raw='{malformed legacy data';
const password='a recovery passphrase';
const status: storage.VaultStatus={vault_exists:true,unlocked:false,generation:1,session_active:true,lock_reason:'manual',legacy_files:[],biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false};

async function renderRecovery(isCurrent=()=>true) {
 await act(async()=>root.render(<Recovery raw={raw} generation={0} isCurrent={isCurrent} onRestored={()=>{}} onLock={async()=>{}}/>));
}
async function submit(form: HTMLFormElement) {
 await act(async()=>{form.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});
}
function backupForm() { return host.querySelector<HTMLInputElement>('input[name="confirm"]')!.form!; }
function backupData() { return vi.spyOn(FormData.prototype,'get').mockImplementation(name=>name==='password'||name==='confirm'?password:null); }

beforeEach(()=>{(globalThis as typeof globalThis & {IS_REACT_ACT_ENVIRONMENT:boolean}).IS_REACT_ACT_ENVIRONMENT=true;host=document.createElement('div');document.body.appendChild(host);root=createRoot(host);});
afterEach(async()=>{await act(async()=>root.unmount());host.remove();vi.restoreAllMocks();});

describe('vault recovery publication',()=>{
 it('exports only an encrypted artifact and offers extraction after locking',async()=>{
  const encrypt=vi.spyOn(storage,'encryptRecoveryBackup').mockResolvedValue('encrypted artifact');
  const authorize=vi.spyOn(storage,'vaultActivity').mockResolvedValue();
  const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  await renderRecovery();const form=backupData();await submit(backupForm());form.mockRestore();
  expect(encrypt).toHaveBeenCalledWith(raw,password);expect(authorize).toHaveBeenCalledWith(0);
  expect(download).toHaveBeenCalledExactlyOnceWith('GeldApp-recovery.geld','encrypted artifact');
  expect(host.textContent).not.toContain('Download unencrypted JSON');
  expect(host.querySelector('input[name="backup"]')).toBeNull();
  expect(host.textContent).toContain('lock the vault');
  await act(async()=>root.render(<VaultGate status={status} isGenerationCurrent={()=>true} onUnlocked={async()=>{}} reconcileStatus={async()=>{}}/>));
  expect(host.textContent).toContain('Extract an encrypted recovery copy');
  vi.spyOn(storage,'getVaultSessionSnapshot').mockResolvedValue({generation:1,session_active:true,unlocked:false,lock_reason:null});
  const file=new File(['encrypted artifact'],'recovery.geld');Object.defineProperty(file,'arrayBuffer',{value:async()=>new TextEncoder().encode('encrypted artifact').buffer});
  const decrypt=vi.spyOn(storage,'decryptRecoveryBackup').mockResolvedValue(raw);
  const selected=vi.spyOn(FormData.prototype,'get').mockImplementation(name=>name==='backup'?file:name==='password'?password:null);
  await submit(host.querySelector<HTMLInputElement>('input[name="backup"]')!.form!);selected.mockRestore();
  expect(decrypt).toHaveBeenCalledWith('encrypted artifact',password);
  expect(download).toHaveBeenLastCalledWith('GeldApp-recovery.json',raw);
  expect(host.textContent).toContain('Unencrypted recovery JSON download requested');
 });
 it('reports authorization failures without publishing an artifact',async()=>{
  vi.spyOn(storage,'encryptRecoveryBackup').mockResolvedValue('encrypted artifact');
  vi.spyOn(storage,'vaultActivity').mockRejectedValue('Vault locked after inactivity.');
  const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  await renderRecovery();const form=backupData();await submit(backupForm());form.mockRestore();
  expect(download).not.toHaveBeenCalled();expect(host.querySelector('[role="alert"]')?.textContent).toContain('Vault locked after inactivity.');
 });
 it('does not publish an in-flight backup after generation invalidation',async()=>{
  let current=true;let release!:(value:string)=>void;
  const pending=new Promise<string>(resolve=>{release=resolve;});
  vi.spyOn(storage,'encryptRecoveryBackup').mockReturnValue(pending);
  const authorize=vi.spyOn(storage,'vaultActivity').mockResolvedValue();
  const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  await renderRecovery(()=>current);const form=backupData();
  await act(async()=>{backupForm().dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));await Promise.resolve();});
  current=false;await act(async()=>{release('encrypted artifact');await pending;});form.mockRestore();
  expect(authorize).not.toHaveBeenCalled();expect(download).not.toHaveBeenCalled();
 });
 it('reports extraction errors and never downloads on a wrong passphrase',async()=>{
  const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  vi.spyOn(storage,'decryptRecoveryBackup').mockRejectedValue(new Error('Could not unlock backup. Check your passphrase and file.'));
  await act(async()=>root.render(<VaultGate status={status} isGenerationCurrent={()=>true} onUnlocked={async()=>{}} reconcileStatus={async()=>{}}/>));
  const file=new File(['encrypted'],'recovery.geld');Object.defineProperty(file,'arrayBuffer',{value:async()=>new TextEncoder().encode('encrypted').buffer});
  const selected=vi.spyOn(FormData.prototype,'get').mockImplementation(name=>name==='backup'?file:name==='password'?'wrong':null);
  await submit(host.querySelector<HTMLInputElement>('input[name="backup"]')!.form!);selected.mockRestore();
  expect(download).not.toHaveBeenCalled();expect(host.textContent).toContain('Could not unlock backup');
 });
 it('clears credentials immediately and suppresses publication after unmount',async()=>{
  let release!:(value:string)=>void;const pending=new Promise<string>(resolve=>{release=resolve;});
  vi.spyOn(storage,'decryptRecoveryBackup').mockReturnValue(pending);
  const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  await act(async()=>root.render(<VaultGate status={status} isGenerationCurrent={()=>true} onUnlocked={async()=>{}} reconcileStatus={async()=>{}}/>));
  const input=host.querySelector<HTMLInputElement>('input[name="backup"]')!;const form=input.form!;
  const secret=form.querySelector<HTMLInputElement>('input[name="password"]')!;secret.value=password;
  const reset=vi.spyOn(form,'reset');const file=new File(['encrypted'],'recovery.geld');Object.defineProperty(file,'arrayBuffer',{value:async()=>new TextEncoder().encode('encrypted').buffer});
  const selected=vi.spyOn(FormData.prototype,'get').mockImplementation(name=>name==='backup'?file:name==='password'?password:null);
  await act(async()=>{form.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));await Promise.resolve();});
  expect(reset).toHaveBeenCalledOnce();expect(secret.value).toBe('');
  await act(async()=>root.render(<div/>));await act(async()=>{release(raw);await pending;});
  expect(download).not.toHaveBeenCalled();selected.mockRestore();
 });
 it('invalidates in-flight extraction and resets busy on generation change',async()=>{
  let release!:(value:string)=>void;const pending=new Promise<string>(resolve=>{release=resolve;});
  vi.spyOn(storage,'decryptRecoveryBackup').mockReturnValue(pending);const download=vi.spyOn(storage,'download').mockImplementation(()=>{});
  const gate=(generation:number)=><VaultGate status={{...status,generation}} isGenerationCurrent={()=>true} onUnlocked={async()=>{}} reconcileStatus={async()=>{}}/>;
  await act(async()=>root.render(gate(1)));
  const file=new File(['encrypted'],'recovery.geld');Object.defineProperty(file,'arrayBuffer',{value:async()=>new TextEncoder().encode('encrypted').buffer});
  const selected=vi.spyOn(FormData.prototype,'get').mockImplementation(name=>name==='backup'?file:name==='password'?password:null);
  await act(async()=>{host.querySelector<HTMLInputElement>('input[name="backup"]')!.form!.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));await Promise.resolve();});
  await act(async()=>root.render(gate(2)));expect(host.querySelector<HTMLInputElement>('input[name="backup"]')!.form!.querySelector('button')!.disabled).toBe(false);
  await act(async()=>{release(raw);await pending;});expect(download).not.toHaveBeenCalled();selected.mockRestore();
 });
});
