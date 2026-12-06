// Scan the original text before JSON.parse can discard duplicate object members.
export function parseStrictJson(text:string):unknown {
 const objects:(Set<string>|null)[]=[];
 const tokens=/"(?:\\.|[^"\\])*"|[{}\[\]]/g;
 let match:RegExpExecArray|null;
 while((match=tokens.exec(text))) {
  const token=match[0];
  if(token==='{')objects.push(new Set());
  else if(token==='[')objects.push(null);
  else if(token==='}'||token===']')objects.pop();
  else {
   let next=tokens.lastIndex;
   while(next<text.length&&/\s/.test(text[next]))next++;
   if(text[next]!==':')continue;
   const keys=objects[objects.length-1];
   if(keys) {
    const key=JSON.parse(token) as string;
    if(keys.has(key))throw new Error('Duplicate JSON object key.');
    keys.add(key);
   }
  }
 }
 return JSON.parse(text) as unknown;
}
