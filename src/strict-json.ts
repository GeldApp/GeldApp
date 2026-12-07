// Scan the original text before JSON.parse can discard duplicate object members.
export function parseStrictJson(text:string):unknown {
 const maxDepth=128;
 const objects:(Set<string>|null)[]=[];
 let position=0;
 while(position<text.length) {
  const start=position;
  const token=text[position++];
  if(token==='"') {
   let closed=false;
   while(position<text.length) {
    const character=text[position++];
    if(character==='\\') { if(position<text.length)position++; }
    else if(character==='"') { closed=true;break; }
   }
   if(!closed)throw new Error('Unterminated JSON string.');
   let next=position;
   while(next<text.length&&/\s/.test(text[next]))next++;
   if(text[next]!==':')continue;
   const keys=objects[objects.length-1];
   if(keys) {
    const key=JSON.parse(text.slice(start,position)) as string;
    if(keys.has(key))throw new Error('Duplicate JSON object key.');
    keys.add(key);
   }
  }
  else if(token==='{'||token==='[') {
   if(objects.length>=maxDepth)throw new Error('JSON nesting exceeds 128 levels.');
   objects.push(token==='{'?new Set():null);
  }
  else if(token==='}'||token===']') {
   if(!objects.length||(token==='}' ? objects[objects.length-1]===null : objects[objects.length-1]!==null))throw new Error('Invalid JSON nesting.');
   objects.pop();
  }
 }
 return JSON.parse(text) as unknown;
}
