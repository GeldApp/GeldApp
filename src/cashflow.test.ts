import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { Cashflow } from './App';
import { demoLedger } from './demo';

describe('cash flow privacy',()=>{
 it('renders the same neutral chart regardless of hidden transaction amounts',()=>{
  const ledger=demoLedger();
  const changed={...ledger,transactions:ledger.transactions.map(t=>({...t,amount:t.amount*7}))};
  for(const count of [3,6]){
   const render=(hidden:boolean,source=ledger)=>renderToStaticMarkup(createElement(Cashflow,{ledger:source,month:'2026-12',count,hidden}));
   const hidden=render(true);
   expect(hidden).toBe(render(true,changed));
   expect(hidden).toContain('Values hidden.');
   expect(hidden).not.toMatch(/<svg|<polyline|chart-tooltip|income-point|expense-point|<button|style=/);
   const visible=render(false);
   expect(visible).toContain('<polyline');
   expect(visible).toContain('chart-tooltip');
   expect(visible).toContain('money in');
   expect(visible).not.toBe(render(false,changed));
  }
 });
});
