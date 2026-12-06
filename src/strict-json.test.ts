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
});
