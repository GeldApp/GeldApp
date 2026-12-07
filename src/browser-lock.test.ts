// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { demoLedger } from './demo';
import { restoreBrowserLedger, saveLedger } from './storage';

const key='geldapp.ledger.v1';
afterEach(()=>{localStorage.clear();vi.restoreAllMocks();Reflect.deleteProperty(navigator,'locks');});

describe('browser ledger locking',()=>{
 it('serializes writers and refuses a stale recovery snapshot',async()=>{
  const queue:(()=>void)[]=[];
  Object.defineProperty(navigator,'locks',{configurable:true,value:{request:(_name:string,work:()=>unknown)=>new Promise((resolve,reject)=>queue.push(()=>{try{resolve(work());}catch(e){reject(e);}}))}});
  const original='legacy';localStorage.setItem(key,original);
  const newer=demoLedger();newer.transactions[0].note='newer write';
  const save=saveLedger(newer,0);const restore=restoreBrowserLedger(demoLedger(),original);
  expect(queue).toHaveLength(2);queue.shift()!();await save;queue.shift()!();
  await expect(restore).rejects.toThrow('changed in another tab');
  expect(JSON.parse(localStorage.getItem(key)!).transactions[0].note).toBe('newer write');
 });
 it('fails closed without cross-tab locks',async()=>{
  Object.defineProperty(navigator,'locks',{configurable:true,value:undefined});localStorage.setItem(key,'legacy');
  await expect(saveLedger(demoLedger(),0)).rejects.toThrow('locking is unavailable');
  await expect(restoreBrowserLedger(demoLedger(),'legacy')).rejects.toThrow('locking is unavailable');
  expect(localStorage.getItem(key)).toBe('legacy');
 });
});
