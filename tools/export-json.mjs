const decoder=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});
function check(ok) { if (!ok) throw new Error(); }

// Bound nesting and work before using a reviver. Never silently collapse
// repeated keys in _source or metadata, including escaped equivalents.
export function parseResponse(bytes,maxDepth,maxTokens,reviver) {
  const raw=decoder.decode(bytes);
  const stack=[];
  let tokens=0;
  for (let i=0;i<raw.length;i++) {
    const c=raw[i];
    if (c==='{' || c==='[') {
      check(stack.length<maxDepth);
      stack.push(c==='{'?new Set():null);
    } else if (c==='}' || c===']') stack.pop();
    else if (c==='"') {
      const start=i;
      while (raw[++i]!=='"') {
        check(i<raw.length);
        if (raw[i]==='\\') i++;
      }
      let next=i+1;
      while (next<raw.length && /\s/.test(raw[next])) next++;
      if (raw[next]===':') {
        const name=JSON.parse(raw.slice(start,i+1));
        const keys=stack.at(-1);
        check(!keys.has(name));
        keys.add(name);
      }
    } else if (c!==',' && c!==':') continue;
    check(++tokens<=maxTokens);
  }
  return JSON.parse(raw,reviver);
}
