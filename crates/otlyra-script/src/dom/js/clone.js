// ---------------------------------------------------------------- Structured clone, as text
// The serialization a worker's messages cross threads in (HTML §2.7.3,
// StructuredSerialize / StructuredDeserialize), written as JSON so that it is
// plain text on the way. Shared by the page's glue and every worker's.
//
// Each value is a record: ['u'] undefined, ['z'] null, ['b', bool],
// ['n', number-as-string], ['s', string], ['i', bigint], or an object with a
// number that later records refer back to with ['r', number] — which is what
// keeps shared references and cycles. Functions, symbols and DOM nodes are
// not serializable, and throw DataCloneError as a browser does.

const cloneError = (what) =>
  typeof DOMException === 'function'
    ? new DOMException(`${what} could not be cloned.`, 'DataCloneError')
    : new TypeError(`${what} could not be cloned.`);

// Capture the realm's built-ins before author code can replace them. A type
// name in a serialized record is never an instruction to look up a global.
const cloneViewTypes = {
  __proto__: null,
  DataView, Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
  Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array,
  Float16Array: typeof Float16Array === 'function' ? Float16Array : undefined,
};
const cloneErrorTypes = {
  __proto__: null,
  Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError,
  AggregateError: typeof AggregateError === 'function' ? AggregateError : undefined,
};
const cloneBuiltins = { Array, BigInt, Date, Map, Number, Object, RegExp, Set };
const cloneParse = JSON.parse;
const cloneDefineProperty = Object.defineProperty;

const bytesToText = (bytes) => {
  let text = '';
  for (let at = 0; at < bytes.length; at += 8192) {
    text += String.fromCharCode.apply(null, bytes.subarray(at, at + 8192));
  }
  return text;
};

const textToBytes = (text) => {
  const bytes = new cloneViewTypes.Uint8Array(text.length);
  for (let at = 0; at < text.length; at++) bytes[at] = text.charCodeAt(at);
  return bytes;
};

const cloneSerialize = (root, forStorage = false) => {
  const seen = new Map();
  const encode = (value) => {
    switch (typeof value) {
      case 'undefined': return ['u'];
      case 'boolean': return ['b', value];
      case 'number': return ['n', Object.is(value, -0) ? '-0' : String(value)];
      case 'string': return ['s', value];
      case 'bigint': return ['i', String(value)];
      case 'symbol': throw cloneError('Symbol()');
      case 'function': throw cloneError(String(value).slice(0, 60));
    }
    if (value === null) return ['z'];
    if (seen.has(value)) return ['r', seen.get(value)];
    const id = seen.size;
    seen.set(value, id);
    if (typeof Node === 'function' && value instanceof Node) throw cloneError(String(value));
    if (value instanceof Date) return ['d', id, String(value.getTime())];
    if (value instanceof RegExp) return ['x', id, value.source, value.flags];
    if (value instanceof ArrayBuffer) return ['B', id, bytesToText(new Uint8Array(value))];
    if (forStorage && typeof SharedArrayBuffer === 'function' && value instanceof SharedArrayBuffer) {
      throw cloneError('SharedArrayBuffer');
    }
    if (ArrayBuffer.isView(value)) {
      const kind = value instanceof DataView ? 'DataView' : value.constructor.name;
      const length = value instanceof DataView ? value.byteLength : value.length;
      return ['T', id, kind, encode(value.buffer), value.byteOffset, length];
    }
    if (value instanceof Map) return ['m', id, [...value].map(([k, v]) => [encode(k), encode(v)])];
    if (value instanceof Set) return ['e', id, [...value].map(encode)];
    if (value instanceof Error) {
      const error = ['E', id, value.name, value.message, String(value.stack ?? '')];
      if (Object.hasOwn(value, 'cause')) error.push(encode(value.cause));
      return error;
    }
    if (value instanceof Boolean || value instanceof Number || value instanceof String) {
      return ['P', id, encode(value.valueOf())];
    }
    if (typeof Blob === 'function' && value instanceof Blob) throw cloneError('Blob');
    if (Array.isArray(value)) {
      const entries = [];
      for (const key of Object.keys(value)) entries.push([key, encode(value[key])]);
      return ['a', id, value.length, entries];
    }
    const entries = [];
    for (const key of Object.keys(value)) entries.push([key, encode(value[key])]);
    return ['o', id, entries];
  };
  return JSON.stringify(encode(root));
};

const cloneDeserialize = (text) => {
  const made = [];
  const setProperty = (object, key, value) =>
    cloneDefineProperty(object, key, { value, writable: true, enumerable: true, configurable: true });
  const decode = (record) => {
    switch (record[0]) {
      case 'u': return undefined;
      case 'z': return null;
      case 'b': return record[1];
      case 'n': return cloneBuiltins.Number(record[1]);
      case 's': return record[1];
      case 'i': return cloneBuiltins.BigInt(record[1]);
      case 'r': return made[record[1]];
      case 'd': return (made[record[1]] = new cloneBuiltins.Date(cloneBuiltins.Number(record[2])));
      case 'x': return (made[record[1]] = new cloneBuiltins.RegExp(record[2], record[3]));
      case 'B': return (made[record[1]] = textToBytes(record[2]).buffer);
      case 'T': {
        const id = record[1];
        const buffer = decode(record[3]);
        const type = typeof record[2] === 'string' ? cloneViewTypes[record[2]] : undefined;
        const Kind = type ?? cloneViewTypes.Uint8Array;
        return (made[id] = new Kind(buffer, record[4], record[5]));
      }
      case 'm': {
        const map = (made[record[1]] = new cloneBuiltins.Map());
        for (const [k, v] of record[2]) map.set(decode(k), decode(v));
        return map;
      }
      case 'e': {
        const set = (made[record[1]] = new cloneBuiltins.Set());
        for (const v of record[2]) set.add(decode(v));
        return set;
      }
      case 'E': {
        const type = typeof record[2] === 'string' ? cloneErrorTypes[record[2]] : undefined;
        const Kind = type ?? cloneErrorTypes.Error;
        const error = (made[record[1]] = Kind === cloneErrorTypes.AggregateError ? new Kind([], record[3]) : new Kind(record[3]));
        if (record[4]) error.stack = record[4];
        if (record[5]) cloneDefineProperty(error, 'cause', { value: decode(record[5]), writable: true, configurable: true });
        return error;
      }
      case 'P': return (made[record[1]] = cloneBuiltins.Object(decode(record[2])));
      case 'a': {
        const array = (made[record[1]] = new cloneBuiltins.Array(record[2]));
        for (const [key, value] of record[3]) setProperty(array, key, decode(value));
        return array;
      }
      case 'o': {
        const object = (made[record[1]] = {});
        for (const [key, value] of record[2]) setProperty(object, key, decode(value));
        return object;
      }
      default: return undefined;
    }
  };
  return decode(cloneParse(text));
};
