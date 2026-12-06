// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { demoLedger } from './demo';
import { MAX_ACCOUNTS, MAX_LEDGER_BYTES, MAX_TEXT_BYTES } from './domain';

const native = vi.hoisted(() => ({ enabled:false, browserPreview:false, raw:'', calls:[] as string[], exportJson:null as null|(()=>Promise<string>) }));
vi.mock('@tauri-apps/api/core', () => ({
 isTauri:()=>native.enabled,
 invoke:async (command:string)=>{native.calls.push(command);if(command==='vault_status')return {vault_exists:true,unlocked:true,legacy_files:[],biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false,generation:0,session_active:true,lock_reason:null,browser_preview:native.browserPreview};if(command==='vault_session_snapshot')return {generation:0,unlocked:true,session_active:true};if(command==='load_ledger')return native.raw;if(command==='export_recovery_json'&&native.exportJson)return native.exportJson();return undefined;},
}));
vi.mock('@tauri-apps/api/app', () => ({ getVersion:async()=> 'test' }));
vi.mock('@tauri-apps/api/event', () => ({ listen:async()=>()=>{} }));
import App from './App';
import * as storage from './storage';

let host:HTMLDivElement;let root:Root;
const click = async (element:Element) => {await act(async()=>{(element as HTMLElement).click();});};
function button(text:string) { const result=[...host.querySelectorAll('button')].find(el=>el.textContent?.includes(text));if(!result)throw new Error(`Missing button: ${text}`);return result; }
function change(element:HTMLInputElement|HTMLTextAreaElement,value:string) {const prototype=element instanceof HTMLTextAreaElement?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;Object.getOwnPropertyDescriptor(prototype,'value')!.set!.call(element,value);element.dispatchEvent(new Event('input',{bubbles:true}));}
async function mount() { await act(async()=>{root.render(<App/>);await Promise.resolve();}); }
async function submitRecovery(text:string,size?:number,bytes?:Uint8Array) {
 const file=new File([text],'corrected.json',{type:'application/json'});
 const data=bytes??new TextEncoder().encode(text);
 Object.defineProperty(file,'arrayBuffer',{value:async()=>data.slice().buffer});
 if(size!==undefined)Object.defineProperty(file,'size',{value:size});
 const get=vi.spyOn(FormData.prototype,'get').mockImplementation((name:string)=>name==='file'?file:null);
 const form=host.querySelector<HTMLInputElement>('input[name="file"]')!.form!;
 try {await act(async()=>{form.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});} finally {get.mockRestore();}
}
beforeEach(()=>{(globalThis as typeof globalThis & {IS_REACT_ACT_ENVIRONMENT:boolean}).IS_REACT_ACT_ENVIRONMENT=true;native.enabled=false;native.browserPreview=false;native.raw='';native.calls=[];native.exportJson=null;localStorage.clear();host=document.createElement('div');document.body.appendChild(host);root=createRoot(host);});
afterEach(async()=>{await act(async()=>root.unmount());host.remove();vi.restoreAllMocks();vi.unstubAllGlobals();});

describe('ledger changes in the workspace',()=>{
 it.each([false,true])('rejects an oversized note and accepts a later edit (native: %s)',async(isNative)=>{
  const ledger=demoLedger();native.enabled=isNative;native.raw=JSON.stringify(ledger);localStorage.setItem('geldapp.ledger.v1',native.raw);await mount();
  await click(button('REWE'));const note=host.querySelector('textarea')!;const original=note.value;
  await act(async()=>{change(note,'é'.repeat(MAX_TEXT_BYTES/2+1));});
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Cannot save this change');
  expect(note.value).toBe(original);expect((button('Done') as HTMLButtonElement).disabled).toBe(true);
  expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!).transactions[0].note).toBe(original);expect(native.calls).not.toContain('save_ledger');
  await act(async()=>{change(note,'A valid later edit');});await click(button('Done'));
  expect(host.textContent).toContain('Transaction updated.');
  if(isNative)expect(native.calls).toContain('save_ledger');else expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!).transactions[0].note).toBe('A valid later edit');
 });
 it.each([false,true])('rejects a lone surrogate in a note without saving (native: %s)',async(isNative)=>{
  const ledger=demoLedger();native.enabled=isNative;native.raw=JSON.stringify(ledger);localStorage.setItem('geldapp.ledger.v1',native.raw);await mount();
  await click(button('REWE'));const note=host.querySelector('textarea')!;const original=note.value;
  await act(async()=>{change(note,'invalid \ud800');});
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Cannot save this change');
  expect(note.value).toBe(original);expect((button('Done') as HTMLButtonElement).disabled).toBe(true);
  expect(localStorage.getItem('geldapp.ledger.v1')).toBe(native.raw);expect(native.calls).not.toContain('save_ledger');
 });
 it('keeps the existing ledger when adding an account would exceed the collection limit',async()=>{
  const ledger=demoLedger();ledger.accounts=Array.from({length:MAX_ACCOUNTS},(_,i)=>({...ledger.accounts[0],id:i===0?'n26':i===1?'ing':i===2?'cash':`account-${i}`}));localStorage.setItem('geldapp.ledger.v1',JSON.stringify(ledger));await mount();
  await click(button('Accounts'));await click(button('Add account'));
  const name=host.querySelector<HTMLInputElement>('input[name="name"]')!,balance=host.querySelector<HTMLInputElement>('input[name="balance"]')!;
  await act(async()=>{change(name,'New account');change(balance,'0');});
  await act(async()=>{name.form!.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('collection limits');expect(host.querySelector('[role="dialog"]')).not.toBeNull();
  expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!).accounts).toHaveLength(MAX_ACCOUNTS);expect(host.textContent).not.toContain('Manual account added.');
 });
 it('opens authenticated legacy data in recovery without writing or discarding it',async()=>{
  const ledger=demoLedger();ledger.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);native.enabled=true;native.raw=JSON.stringify(ledger);await mount();
  expect(host.textContent).toContain('Your vault needs recovery.');expect(host.textContent).toContain('Normal editing is disabled');expect(host.textContent).toContain('Download unencrypted JSON');
  expect(native.calls).toContain('load_ledger');expect(native.calls).not.toContain('save_ledger');expect(native.raw).toContain(ledger.transactions[0].note);
 });
 it.each(['text','collection'])('exports the unchanged browser ledger when legacy %s exceeds limits',async(kind)=>{
  const ledger=demoLedger();
  if(kind==='text')ledger.transactions[0].note='é'.repeat(MAX_TEXT_BYTES/2+1);
  else ledger.accounts=Array.from({length:MAX_ACCOUNTS+1},(_,i)=>({...ledger.accounts[0],id:`account-${i}`}));
  const raw=JSON.stringify(ledger);localStorage.setItem('geldapp.ledger.v1',raw);
  const setItem=vi.spyOn(Storage.prototype,'setItem');
  let downloaded:Blob|undefined;
  vi.stubGlobal('URL',Object.assign(URL,{createObjectURL:vi.fn((blob:Blob)=>{downloaded=blob;return 'blob:recovery';}),revokeObjectURL:vi.fn()}));
  vi.spyOn(HTMLAnchorElement.prototype,'click').mockImplementation(()=>{});
  await mount();
  expect(host.textContent).toContain('Your browser data needs recovery.');
  expect(host.textContent).toContain('normal editing is disabled');
  expect(button('Validate and restore corrected ledger')).toBeDefined();
  await click(button('Download unencrypted JSON'));
  if(!downloaded)throw new Error('Recovery download was not created');const blob:Blob=downloaded;
  const contents=await new Promise<string>((resolve,reject)=>{const reader=new FileReader();reader.onload=()=>resolve(reader.result as string);reader.onerror=()=>reject(reader.error);reader.readAsText(blob);});
  expect(contents).toBe(raw);expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);expect(setItem).not.toHaveBeenCalled();
 });
 it('offers export and corrected restore for an oversized stored browser ledger',async()=>{
  const raw=' '.repeat(MAX_LEDGER_BYTES+1);const getItem=vi.spyOn(Storage.prototype,'getItem').mockReturnValue(raw);const setItem=vi.spyOn(Storage.prototype,'setItem');
  await mount();
  expect(host.textContent).toContain('Your browser data needs recovery.');expect(button('Download unencrypted JSON')).toBeDefined();
  expect(button('Validate and restore corrected ledger')).toBeDefined();expect(getItem).toHaveBeenCalled();expect(setItem).not.toHaveBeenCalled();
 });
 it.each(['malformed','invalid','oversized'])('rejects a %s corrected browser ledger without replacing the original',async(kind)=>{
  const ledger=demoLedger();ledger.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);
  const raw=JSON.stringify(ledger);localStorage.setItem('geldapp.ledger.v1',raw);const setItem=vi.spyOn(Storage.prototype,'setItem');await mount();
  const candidate=kind==='malformed'?'{broken':kind==='invalid'?raw:JSON.stringify(demoLedger());
  await submitRecovery(candidate,kind==='oversized'?MAX_LEDGER_BYTES+1:undefined);
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Could not restore the corrected ledger');
  expect(host.textContent).toContain('Your browser data needs recovery.');expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);expect(setItem).not.toHaveBeenCalled();
 });
 it.each([false,true])('rejects invalid UTF-8 in corrected JSON without saving (native: %s)',async(isNative)=>{
  const legacy=demoLedger();legacy.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);
  const raw=JSON.stringify(legacy);native.enabled=isNative;native.raw=raw;if(!isNative)localStorage.setItem('geldapp.ledger.v1',raw);
  const setItem=vi.spyOn(Storage.prototype,'setItem');await mount();
  const candidate=demoLedger();candidate.transactions[0].note='INVALID_BYTE';const text=JSON.stringify(candidate);
  const bytes=new TextEncoder().encode(text.replace('INVALID_BYTE','?'));bytes[bytes.indexOf(63)]=0xff;
  await submitRecovery(text,undefined,bytes);
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('valid UTF-8');
  expect(host.textContent).toContain(isNative?'Your vault needs recovery.':'Your browser data needs recovery.');
  expect(native.calls).not.toContain('save_ledger');expect(setItem).not.toHaveBeenCalled();
  if(isNative)expect(native.raw).toBe(raw);else expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);
 });
 it('rejects invalid UTF-8 CSV without changing the ledger',async()=>{
  const raw=JSON.stringify(demoLedger());localStorage.setItem('geldapp.ledger.v1',raw);await mount();
  const setItem=vi.spyOn(Storage.prototype,'setItem');await click(button('Settings'));await click(button('Import transactions'));
  const bytes=new TextEncoder().encode('date,merchant,amount,category,note\n2026-11-15,Caf?,-4.50,Food & drink,Latte');bytes[bytes.indexOf(63)]=0xff;
  const file=new File([bytes],'transactions.csv',{type:'text/csv'});
  Object.defineProperty(file,'arrayBuffer',{value:async()=>bytes.slice().buffer});
  const input=host.querySelector<HTMLInputElement>('input[type="file"]')!;Object.defineProperty(input,'files',{value:[file]});
  await act(async()=>{input.form!.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('valid UTF-8');
  expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);expect(setItem).not.toHaveBeenCalled();
 });
 it('does not overwrite browser data changed after recovery began',async()=>{
  localStorage.setItem('geldapp.ledger.v1','{broken');await mount();
  const newer=JSON.stringify(demoLedger());localStorage.setItem('geldapp.ledger.v1',newer);
  await submitRecovery(JSON.stringify(demoLedger()));
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('changed in another tab');
  expect(localStorage.getItem('geldapp.ledger.v1')).toBe(newer);
 });
 it.each([false,true])('rejects duplicate keys in corrected recovery data (native=%s)',async isNative=>{
  const raw='{broken';native.enabled=isNative;native.raw=raw;if(!isNative)localStorage.setItem('geldapp.ledger.v1',raw);await mount();
  const corrected=JSON.stringify(demoLedger()).replace('"accounts":','"accounts":[],"accounts":');
  await submitRecovery(corrected);
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Duplicate JSON object key');
  expect(native.calls).not.toContain('save_ledger');
  if(!isNative)expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);
 });
 it('shows native string rejection from the recovery exporter',async()=>{
  const legacy=demoLedger();legacy.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);
  native.enabled=true;native.raw=JSON.stringify(legacy);native.exportJson=async()=>{throw 'Downloads unavailable';};
  await mount();await click(button('Download unencrypted JSON'));
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Downloads unavailable');
 });
 it('preserves browser data on save failure and permits editing after a successful restore',async()=>{
  const legacy=demoLedger();legacy.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);
  const raw=JSON.stringify(legacy);localStorage.setItem('geldapp.ledger.v1',raw);await mount();
  expect(host.querySelector<HTMLInputElement>('input[type="checkbox"]')?.required).toBe(true);
  const corrected=demoLedger();corrected.transactions[0].note='Café ☕';const setItem=vi.spyOn(Storage.prototype,'setItem').mockImplementation(()=>{throw new Error('Storage full');});
  await submitRecovery(JSON.stringify(corrected));
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('Storage full');
  expect(host.textContent).toContain('Your browser data needs recovery.');expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);
  setItem.mockRestore();await submitRecovery(JSON.stringify(corrected));
  expect(host.textContent).not.toContain('Your browser data needs recovery.');
  expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!)).toEqual(corrected);
  await click(button('REWE'));const note=host.querySelector('textarea')!;
  await act(async()=>{change(note,'Edited after recovery');});await click(button('Done'));
  expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!).transactions[0].note).toBe('Edited after recovery');
 });
 it('offers the exact malformed browser data for recovery and restores only validated data',async()=>{
  const raw='{broken';localStorage.setItem('geldapp.ledger.v1',raw);const setItem=vi.spyOn(Storage.prototype,'setItem');
  let downloaded:Blob|undefined;
  vi.stubGlobal('URL',Object.assign(URL,{createObjectURL:vi.fn((blob:Blob)=>{downloaded=blob;return 'blob:recovery';}),revokeObjectURL:vi.fn()}));
  vi.spyOn(HTMLAnchorElement.prototype,'click').mockImplementation(()=>{});await mount();
  expect(host.textContent).toContain('Your browser data needs recovery.');await click(button('Download unencrypted JSON'));
  const contents=await new Promise<string>((resolve,reject)=>{const reader=new FileReader();reader.onload=()=>resolve(reader.result as string);reader.onerror=()=>reject(reader.error);reader.readAsText(downloaded!);});
  expect(contents).toBe(raw);await submitRecovery('{still broken');expect(setItem).not.toHaveBeenCalled();expect(localStorage.getItem('geldapp.ledger.v1')).toBe(raw);
  const corrected=demoLedger();await submitRecovery(JSON.stringify(corrected));expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!)).toEqual(corrected);
 });
 it('does not release recovery plaintext when native authorization fails or the session changes',async()=>{
  const legacy=demoLedger();legacy.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);native.enabled=true;native.raw=JSON.stringify(legacy);
  const create=vi.fn(()=> 'blob:recovery');vi.stubGlobal('URL',Object.assign(URL,{createObjectURL:create,revokeObjectURL:vi.fn()}));vi.spyOn(HTMLAnchorElement.prototype,'click').mockImplementation(()=>{});
  native.exportJson=async()=>{throw new Error('Vault locked after inactivity.');};await mount();await click(button('Download unencrypted JSON'));
  expect(create).not.toHaveBeenCalled();expect(native.calls).toContain('export_recovery_json');expect(host.textContent).toContain('Vault locked after inactivity.');
  let release!:(path:string)=>void;const pending=new Promise<string>(resolve=>{release=resolve;});native.exportJson=()=>pending;
  await act(async()=>{button('Download unencrypted JSON').click();await Promise.resolve();});
  await act(async()=>{root.unmount();release('/Downloads/recovery.json');await pending;});
  expect(create).not.toHaveBeenCalled();root=createRoot(host);
 });
 it('ignores a stale browser load after a corrected restore',async()=>{
  native.enabled=true;native.browserPreview=true;
  const legacy=demoLedger();legacy.transactions[0].note='x'.repeat(MAX_TEXT_BYTES+1);const raw=JSON.stringify(legacy);localStorage.setItem('geldapp.ledger.v1',raw);
  vi.spyOn(storage,'saveLedger').mockImplementation(async ledger=>{localStorage.setItem('geldapp.ledger.v1',JSON.stringify(ledger));});
  let rejectOld!:(error:Error)=>void;const old=new Promise<null>((_,reject)=>{rejectOld=reject;});const load=vi.spyOn(storage,'loadLedger').mockImplementationOnce(()=>old).mockImplementationOnce(async()=>{throw new storage.LedgerRecoveryRequired(raw);});
  await mount();await act(async()=>{window.dispatchEvent(new Event('focus'));await Promise.resolve();});
  expect(load).toHaveBeenCalledTimes(2);expect(host.textContent).toContain('Your browser data needs recovery.');
  const corrected=demoLedger();await submitRecovery(JSON.stringify(corrected));
  await act(async()=>{rejectOld(new storage.LedgerRecoveryRequired(raw));await Promise.resolve();});
  expect(host.textContent).not.toContain('Your browser data needs recovery.');expect(JSON.parse(localStorage.getItem('geldapp.ledger.v1')!)).toEqual(corrected);
 });
});
