// Bind an explicit vector field to a caller-supplied encoding contract.
import {createHash} from 'node:crypto';

export function vectorProfile(spec){
  const {model,revision,preprocessing,dimension}=spec;
  const labels=[model,revision,preprocessing];
  if(Object.keys(spec).length!==4 || !labels.every(s=>typeof s==='string' && /^[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}$/.test(s))
    || !Number.isInteger(dimension) || dimension<1 || dimension>2048){
    throw new TypeError('Expected model, revision, preprocessing and dimension');
  }
  const key=JSON.stringify(['rustsearch-vector-v1',...labels,dimension]);
  const field='vec_'+createHash('sha256').update(key).digest('hex');
  const properties=Object.freeze({[field]:Object.freeze({type:'knn_vector',dimension})});
  function checked(values){
    if(!Array.isArray(values) || values.length!==dimension)throw new TypeError('Invalid vector dimension');
    const copy=Array.from(values);
    if(!copy.every(x=>Number.isFinite(x) && Number.isFinite(Math.fround(x)))){
      throw new TypeError('Expected finite float32 coordinates');
    }
    return copy;
  }
  const embed=values=>({[field]:checked(values)});
  function clause(input,textOnly){
    if(!input || typeof input!=='object' || Array.isArray(input) || Object.keys(input).length!==1){
      throw new TypeError('Expected one field');
    }
    const [[key,value]]=Object.entries(input);
    const string=typeof value==='string' && value.trim().length>0;
    if(!/^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(key) ||
      !(string || (!textOnly && (typeof value==='boolean' || Number.isSafeInteger(value))))){
      throw new TypeError('Invalid field or value');
    }
    return {[key]:value};
  }
  function query(encoded,k,filter){
    if(!encoded || !Object.hasOwn(encoded,field) || Object.keys(encoded).length!==1){
      throw new TypeError('Vector profile mismatch');
    }
    if(!Number.isInteger(k) || k<1 || k>100)throw new RangeError('Expected 1 to 100 neighbors');
    const options={vector:checked(encoded[field]),k};
    if(filter!==undefined)options.filter={term:clause(filter,false)};
    return {size:k,query:{knn:{[field]:options}}};
  }
  function hybrid(encoded,k,text,filter){
    const {knn}=query(encoded,k,filter).query;
    return {size:k,query:{rustsearch_rrf:{text:clause(text,true),knn}}};
  }
  // The shorter field is a projection of this exact encoding revision.
  function project(width){
    if(!Number.isInteger(width) || width<1 || width>=dimension)throw new RangeError('Invalid prefix width');
    const prefix=field+'_prefix_'+width;
    const mappings=Object.freeze({...properties,[prefix]:Object.freeze({type:'knn_vector',dimension:width})});
    function pair(encoded){
      const full=query(encoded,1).query.knn[field].vector;
      return {[field]:full,[prefix]:full.slice(0,width)};
    }
    function search(encoded,k,budget,filter){
      if(!Number.isInteger(k) || k<1 || k>budget)throw new RangeError('Invalid rerank size');
      const options=query(encoded,budget,filter).query.knn[field];
      const q=options.vector;
      const body={size:budget,query:{knn:{[prefix]:{...options,vector:q.slice(0,width)}}}};
      function rerank(response){
        const hits=response?.hits?.hits;
        if(response?.timed_out!==false || response?._shards?.failed!==0 ||
          !Array.isArray(hits) || hits.length>budget || response.hits.total?.value!==hits.length){
          throw new Error('Incomplete candidate response');
        }
        const ids=new Set();
        const ranked=hits.map(({_id:id,_source:source})=>{
          if(typeof id!=='string' || ids.has(id))throw new Error('Invalid candidate ID');
          ids.add(id);
          const full=checked(source[field]);
          const projected=source[prefix];
          if(!Array.isArray(projected) || projected.length!==width ||
            !full.slice(0,width).every((x,i)=>x===projected[i]))throw new Error('Inconsistent projection');
          let distance=0;
          for(let i=0;i<dimension;i++)distance+=(Math.fround(full[i])-Math.fround(q[i]))**2;
          return {id,distance,source};
        });
        return ranked.sort((a,b)=>a.distance-b.distance ||
          Buffer.compare(Buffer.from(a.id),Buffer.from(b.id))).slice(0,k);
      }
      return {body,rerank};
    }
    return Object.freeze({properties:mappings,embed:pair,search});
  }
  return Object.freeze({field,properties,embed,query,hybrid,project});
}
