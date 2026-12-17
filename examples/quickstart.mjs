// Prepare provider requests and tool data without sending anything.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

let sdkURL;
try { sdkURL = import.meta.resolve('tokenfold'); }
catch (error) {
  if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error;
  sdkURL = new URL('../packages/tokenfold/dist/index.js', import.meta.url);
}
const { prepare, prepareRequest, restore } = await import(sdkURL);
const here = name => new URL(name, import.meta.url);
const body = JSON.parse(await readFile(here('openai_payload.json'), 'utf8'));
const request = await prepareRequest(body, { protocol: 'openai_chat' });
console.log('== OpenAI request ==', String(request));

const source = await readFile(here('api_response.json'), 'utf8');
const data = await prepare(source, { mode: 'observe' });
assert.equal(data.output, source);
console.log('== generic JSON preview ==', String(data));

const compact = await prepare(source);
assert.deepEqual(JSON.parse(compact.output), JSON.parse(source));
console.log('== default JSON ==', String(compact));

const folded = await prepare(source, { representation: 'folded' });
assert.deepEqual(JSON.parse(await restore(folded.output)), JSON.parse(source));
console.log('== explicit folded ==', String(folded));
