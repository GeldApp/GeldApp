import { describe, expect, it } from 'vitest';
import { parseStrictJson } from './strict-json';

describe('strict JSON',()=>{
 it('rejects duplicate keys at any depth, including escaped equivalents',()=>{
  for(const text of ['{"a":1,"a":2}','{"x":[{"a":1,"\\u0061":2}]}'])
   expect(()=>parseStrictJson(text)).toThrow('Duplicate JSON object key');
 });
 it('allows the same key in distinct objects and punctuation in strings',()=>{
  expect(parseStrictJson('{"x":[{"a":"}:"},{"a":2}]}')).toEqual({x:[{a:'}:'},{a:2}]});
 });
 it('bounds nesting before allocating unbounded object sets and rejects malformed nesting',()=>{
  expect(parseStrictJson('['.repeat(128)+'0'+']'.repeat(128))).toBeDefined();
  for(const text of ['['.repeat(129)+'0'+']'.repeat(129),'{'.repeat(129),'{]',']','{"a":1'])
   expect(()=>parseStrictJson(text)).toThrow();
 });
 it('rejects long unterminated strings containing escaped quotes',()=>{
  expect(()=>parseStrictJson('{"a":"'+ '\\"'.repeat(100_000))).toThrow('Unterminated JSON string.');
 });
});
