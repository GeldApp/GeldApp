// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RecoveryExtractor } from './Recovery';

const native=vi.hoisted(()=>vi.fn());
vi.mock('@tauri-apps/api/core',()=>({isTauri:()=>true,invoke:native}));
let host:HTMLDivElement;
let root:Root;
beforeEach(()=>{
 (globalThis as typeof globalThis & {IS_REACT_ACT_ENVIRONMENT:boolean}).IS_REACT_ACT_ENVIRONMENT=true;
 host=document.createElement('div');document.body.appendChild(host);root=createRoot(host);native.mockReset();
});
afterEach(async()=>{await act(async()=>root.unmount());host.remove();});
async function render(){await act(async()=>root.render(<RecoveryExtractor generation={7} isCurrent={()=>true}/>));}
async function submit(){
 const input=host.querySelector<HTMLInputElement>('input[name=password]')!;input.value='secret';
 await act(async()=>{host.querySelector('form')!.dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));});
 expect(input.value).toBe('');
}

describe('native recovery extraction',()=>{
 it('reports an approved save only after the native operation succeeds',async()=>{
  let finish!:(value:boolean)=>void;
  native.mockImplementation((command)=>command==='begin_recovery'?Promise.resolve(2):command==='extract_recovery'?new Promise(resolve=>{finish=resolve as (value:boolean)=>void;}):Promise.resolve());
  await render();await submit();
  expect(host.textContent).not.toContain('Recovery JSON saved');
  expect(native).toHaveBeenCalledWith('extract_recovery',{generation:7,id:2,passphrase:'secret'});
  await act(async()=>finish(true));
  expect(host.textContent).toContain('Recovery JSON saved');
 });
 it('reports picker cancellation and authentication errors without claiming a save',async()=>{
  native.mockImplementation((command)=>command==='begin_recovery'?Promise.resolve(2):command==='extract_recovery'?Promise.resolve(false):Promise.resolve());
  await render();await submit();expect(host.textContent).toContain('cancelled; no file was saved');
  native.mockImplementation((command)=>command==='begin_recovery'?Promise.resolve(3):command==='extract_recovery'?Promise.reject('Wrong passphrase'):Promise.resolve());
  await submit();expect(host.querySelector('[role=alert]')?.textContent).toContain('Wrong passphrase');expect(host.textContent).not.toContain('Recovery JSON saved');
 });
 it('cancels a pending native attempt and ignores its stale completion',async()=>{
  let finish!:(value:boolean)=>void;
  native.mockImplementation((command)=>command==='begin_recovery'?Promise.resolve(2):command==='extract_recovery'?new Promise(resolve=>{finish=resolve as (value:boolean)=>void;}):Promise.resolve());
  await render();await submit();
  const cancel=Array.from(host.querySelectorAll('button')).find(button=>button.textContent==='Cancel recovery')!;
  await act(async()=>cancel.click());expect(native).toHaveBeenCalledWith('cancel_recovery',{id:2});
  await act(async()=>finish(true));expect(host.textContent).not.toContain('Recovery JSON saved');
 });
});
