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
  function query(encoded,k){
    if(!encoded || !Object.hasOwn(encoded,field) || Object.keys(encoded).length!==1){
      throw new TypeError('Vector profile mismatch');
    }
    if(!Number.isInteger(k) || k<1 || k>100)throw new RangeError('Expected 1 to 100 neighbors');
    return {size:k,query:{knn:{[field]:{vector:checked(encoded[field]),k}}}};
  }
  return Object.freeze({field,properties,embed,query});
}
