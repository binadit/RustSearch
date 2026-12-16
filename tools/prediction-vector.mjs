// One local ml.predict_model.0 response and a separately verified profile.
import {parseResponse} from './export-json.mjs';
import {vectorProfile} from './vector-profile.mjs';

function fields(value,...keys){
  if(!value || typeof value!=='object' || Array.isArray(value) ||
    Object.keys(value).length!==keys.length || !keys.every(key=>Object.hasOwn(value,key))){
    throw new TypeError('Unexpected fields');
  }
}

function single(values){
  if(!Array.isArray(values) || values.length!==1)throw new TypeError('Expected a singleton');
  return values[0];
}

export function predictionVector(spec,name){
  if(typeof name!=='string' || !/^[a-zA-Z][a-zA-Z0-9_]{0,63}$/.test(name)){
    throw new TypeError('Expected a named output');
  }
  const profile=vectorProfile(spec);
  const dimension=profile.properties[profile.field].dimension;
  function decode(status,bytes){
    try{
      if(status!==200 || !(bytes instanceof Uint8Array) || bytes.byteLength>131072)throw new Error();
      const reply=parseResponse(bytes,6,2200);
      fields(reply,'inference_results');
      const result=single(reply.inference_results);
      fields(result,'output');
      const tensor=single(result.output);
      fields(tensor,'name','data_type','shape','data');
      if(tensor.name!==name || tensor.data_type!=='FLOAT32' || single(tensor.shape)!==dimension){
        throw new Error();
      }
      return profile.embed(tensor.data);
    }catch{
      throw new TypeError('Invalid prediction response');
    }
  }
  return Object.freeze({profile,decode});
}
