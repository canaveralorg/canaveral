/** Validate release.json against release.schema.json, the only copy of its shape. */
import { readFileSync } from 'node:fs';

const SCHEMA = JSON.parse(readFileSync(new URL('release.schema.json', import.meta.url), 'utf8'));
const KEYWORDS = new Set(['$schema', '$id', '$defs', '$ref', 'title', 'description', 'type', 'const', 'enum', 'pattern',
  'minimum', 'required', 'properties', 'additionalProperties', 'items', 'minItems', 'maxItems']);

function typeOf(value) {
  if (value === null) return 'null';
  if (Array.isArray(value)) return 'array';
  return Number.isSafeInteger(value) ? 'integer' : typeof value;
}

/** Check the JSON Schema keywords this schema uses. An unknown keyword fails instead of passing unread. */
export function check(value, schema = SCHEMA, root = schema, path = 'release.json') {
  const fail = problem => { throw new Error(`${path} ${problem}.`); };
  for (const keyword of Object.keys(schema)) if (!KEYWORDS.has(keyword)) throw new Error(`Unsupported schema keyword ${keyword}.`);
  if (schema.$ref) return check(value, root.$defs[schema.$ref.replace('#/$defs/', '')], root, path);
  if (schema.type && typeOf(value) !== schema.type) fail(`must be of type ${schema.type}`);
  if ('const' in schema && value !== schema.const) fail(`must be ${JSON.stringify(schema.const)}`);
  if (schema.enum && !schema.enum.includes(value)) fail(`must be one of ${schema.enum.join(', ')}`);
  if (schema.pattern && !new RegExp(schema.pattern, 'u').test(value)) fail(`does not match ${schema.pattern}`);
  if (schema.minimum !== undefined && value < schema.minimum) fail(`must be at least ${schema.minimum}`);
  if (schema.type === 'object') {
    for (const name of schema.required ?? []) if (!Object.hasOwn(value, name)) fail(`lacks ${name}`);
    for (const [name, item] of Object.entries(value)) {
      const rule = Object.hasOwn(schema.properties, name) ? schema.properties[name] : undefined;
      if (rule) check(item, rule, root, `${path} ${name}`);
      else if (schema.additionalProperties === false) fail(`has the unknown field ${name}`);
    }
  }
  if (schema.type === 'array') {
    if (value.length < (schema.minItems ?? 0) || value.length > (schema.maxItems ?? Infinity)) fail('has the wrong number of entries');
    value.forEach((item, index) => check(item, schema.items, root, `${path}[${index}]`));
  }
  return value;
}
