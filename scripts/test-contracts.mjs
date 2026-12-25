// Validates every contract fixture against its JSON Schema and proves that
// malformed variants are rejected.
import { readdirSync, readFileSync } from 'node:fs';
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import Ajv2020 from 'ajv/dist/2020.js';
import addFormats from 'ajv-formats';

const root = new URL('../', import.meta.url);
const read = (path) => JSON.parse(readFileSync(new URL(path, root), 'utf8'));
const list = (path) => readdirSync(new URL(path, root)).filter((name) => name.endsWith('.json'));

const ajv = new Ajv2020({ allErrors: true, strict: true, allowUnionTypes: true, strictRequired: false });
addFormats(ajv);
const validators = Object.fromEntries(
  list('contracts/schema/').map((name) => [name.replace('.schema.json', ''), ajv.compile(read(`contracts/schema/${name}`))]),
);

const FIXTURES = {
  'approval.request.json': 'approval-request',
  'download-manifest.sample.json': 'download-manifest',
  'event.turn_started.json': 'event-envelope',
  'execution.request.json': 'execution-request',
};

const check = (schema, value) => ({ ok: validators[schema](value), errors: JSON.stringify(validators[schema].errors) });

test('every fixture has a schema and conforms to it', () => {
  assert.deepEqual(list('contracts/fixtures/').sort(), Object.keys(FIXTURES).sort());
  for (const [fixture, schema] of Object.entries(FIXTURES)) {
    const result = check(schema, read(`contracts/fixtures/${fixture}`));
    assert.ok(result.ok, `${fixture}: ${result.errors}`);
  }
});

test('the manifest embedded in the app conforms', () => {
  const result = check('download-manifest', read('src-tauri/resources/download-manifest.json'));
  assert.ok(result.ok, result.errors);
});

test('removing any required field is rejected', () => {
  for (const [fixture, schema] of Object.entries(FIXTURES)) {
    for (const field of read(`contracts/schema/${schema}.schema.json`).required) {
      const value = read(`contracts/fixtures/${fixture}`);
      delete value[field];
      assert.equal(check(schema, value).ok, false, `${fixture} accepted without ${field}`);
    }
  }
});

test('wrong types and values are rejected', () => {
  const malformed = [
    ['event.turn_started.json', { schema_version: 2 }],
    ['event.turn_started.json', { event_id: 'not-a-uuid' }],
    ['event.turn_started.json', { sequence: -1 }],
    ['event.turn_started.json', { unexpected: true }],
    ['execution.request.json', { ancestry: ['a', 'b', 'c', 'd'] }],
    ['execution.request.json', { capability_id: '' }],
    ['approval.request.json', { decision: 'maybe' }],
    ['approval.request.json', { run_id: 7 }],
    ['download-manifest.sample.json', { artifacts: [] }],
  ];
  for (const [fixture, change] of malformed) {
    const value = { ...read(`contracts/fixtures/${fixture}`), ...change };
    assert.equal(check(FIXTURES[fixture], value).ok, false, `${fixture} accepted ${JSON.stringify(change)}`);
  }
});
