// Scan the original text before JSON.parse can discard duplicate object members.
export function parseStrictJson(text:string):unknown {
 const maxDepth=128;
 const objects:(Set<string>|null)[]=[];
 const tokens=/"(?:\\.|[^"\\])*"|[{}\[\]]/g;
 let match:RegExpExecArray|null;
 while((match=tokens.exec(text))) {
  const token=match[0];
  if(token==='{'||token==='[') {
   if(objects.length>=maxDepth)throw new Error('JSON nesting exceeds 128 levels.');
   objects.push(token==='{'?new Set():null);
  }
  else if(token==='}'||token===']') {
   if(!objects.length||(token==='}' ? objects[objects.length-1]===null : objects[objects.length-1]!==null))throw new Error('Invalid JSON nesting.');
   objects.pop();
  }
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
