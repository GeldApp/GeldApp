// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { demoLedger } from './demo';
import { VaultGate } from './Vault';
import * as storage from './storage';

vi.mock('@tauri-apps/api/core',()=>({isTauri:()=>true,invoke:vi.fn()}));
const host=document.createElement('div');document.body.appendChild(host);const root=createRoot(host);
afterEach(async()=>{await act(async()=>root.unmount());host.remove();vi.restoreAllMocks();});
it('offers a corrected copy for oversized legacy snapshots without migrating the original',async()=>{
 (globalThis as typeof globalThis & {IS_REACT_ACT_ENVIRONMENT:boolean}).IS_REACT_ACT_ENVIRONMENT=true;
 const setup=vi.spyOn(storage,'setupVault').mockResolvedValue();const migrate=vi.spyOn(storage,'migrateLegacyVault').mockResolvedValue();const onUnlocked=vi.fn().mockResolvedValue(undefined);
 const status:storage.VaultStatus={vault_exists:false,unlocked:false,generation:0,session_active:true,lock_reason:null,legacy_files:['ledger.json'],legacy_directory:'/private/geld',biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false};
 await act(async()=>{root.render(<VaultGate status={status} onUnlocked={onUnlocked} isGenerationCurrent={()=>true} reconcileStatus={async()=>{}}/>);});
 expect(host.textContent).toContain('/private/geld');expect(host.querySelectorAll('form[data-vault-setup] input[type=password]')).toHaveLength(2);
 await act(async()=>{host.querySelector<HTMLInputElement>('input[type=checkbox]')!.click();});
 const ledger=demoLedger();const text=JSON.stringify(ledger);const file=new File([text],'corrected.json');Object.defineProperty(file,'arrayBuffer',{value:async()=>new TextEncoder().encode(text).buffer});
 const input=host.querySelector<HTMLInputElement>('input[type=file]')!;Object.defineProperty(input,'files',{value:[file]});
 await act(async()=>{input.dispatchEvent(new Event('change',{bubbles:true}));for(const field of host.querySelectorAll<HTMLInputElement>('form[data-vault-setup] input[type=password]')){Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value')!.set!.call(field,'a long passphrase');field.dispatchEvent(new Event('input',{bubbles:true}));}});
 await act(async()=>{host.querySelector('form[data-vault-setup]')!.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});
 expect(setup).toHaveBeenCalledWith('a long passphrase',ledger,0);expect(migrate).not.toHaveBeenCalled();expect(onUnlocked).toHaveBeenCalledWith(0);
});
