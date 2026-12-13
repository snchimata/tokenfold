import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { InputError, MissingError, RefusedError, Tokenfold, UnavailableError } from '../dist/index.js';

test('SharedContext reopens exact typed values in a new Node process', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-handoff-'));
  const tf = new Tokenfold({ store: true, namespace: 'project', dataDir: dir });
  try {
    const value = { z: [null, false, '日本語', 3.125], a: { int: 42 } };
    const saved = await tf.save(value, { key: 'task-A', ttl: 120 });
    assert.deepEqual(saved, { key: 'task-A', output: '{"z":[null,false,"日本語",3.125],"a":{"int":42}}' });
    assert.deepEqual(await tf.keys(), ['task-A']);
    const sdk = new URL('../dist/index.js', import.meta.url).href;
    const child = execFileSync(process.execPath, ['--input-type=module', '-e', `
      import { Tokenfold } from ${JSON.stringify(sdk)};
      const tf = new Tokenfold({ store: true, namespace: 'project', dataDir: process.argv[1] });
      console.log(JSON.stringify(await tf.load('task-A')));
      if (!await tf.delete('task-A')) process.exitCode = 1;
      tf.close();
    `, dir], { encoding: 'utf8' });
    assert.deepEqual(JSON.parse(child), value);
    await assert.rejects(tf.load('task-A'), { name: MissingError.name, code: 'not_found' });
    assert.equal(await tf.delete('task-A'), false);
    const generated = await tf.save({ number: -0 });
    assert.match(generated.key, /^[0-9a-f]{32}$/);
    assert.equal(generated.output, '{"number":-0.0}');
    assert.ok(Object.is((await tf.load(generated.key)).number, -0));
  } finally {
    tf.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SharedContext validates arguments before touching the store', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-handoff-'));
  const tf = new Tokenfold({ store: true, dataDir: dir });
  const storeless = new Tokenfold();
  try {
    await assert.rejects(storeless.keys(), { name: UnavailableError.name, code: 'needs_store' });
    const secret = 'ghp_' + 'a'.repeat(36);
    for (const [args, options] of [[{ value: secret }, {}], [true, { key: secret }]]) {
      await assert.rejects(tf.save(args, options), error =>
        error instanceof RefusedError && error.code === 'secret_detected' && !String(error).includes(secret));
    }
    await assert.rejects(tf.save({ secretKey: 1n }), error =>
      error instanceof InputError && error.code === 'not_json' && !String(error).includes('secretKey'));
    assert.deepEqual(await tf.keys(), []);
    assert.deepEqual(readdirSync(dir), []);
  } finally {
    storeless.close();
    tf.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test('Python and Node exchange SharedContext records across processes', {
  skip: !process.env.TOKENFOLD_TEST_PARITY_PYTHON,
}, async () => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-handoff-'));
  const tf = new Tokenfold({ store: true, namespace: 'project', dataDir: dir });
  try {
    await tf.save({ z: [null, '東京', -0], a: 1.125 }, { key: 'from-node' });
    const python = code => execFileSync(process.env.TOKENFOLD_TEST_PARITY_PYTHON,
      ['-I', '-X', 'utf8', '-c', code, dir]);
    python(`
import math, sys
from tokenfold import Tokenfold
with Tokenfold(store=True, namespace="other", data_dir=sys.argv[1]) as other:
    assert other.keys() == []
    assert not other.delete("from-node")
    other.save("private", key="from-python")
with Tokenfold(store=True, namespace="project", data_dir=sys.argv[1]) as tf:
    value = tf.load("from-node")
    assert value == {"z": [None, "東京", 0.0], "a": 1.125}
    assert math.copysign(1, value["z"][-1]) == -1
    assert list(value) == ["z", "a"]
    tf.save({"z": ["é", True, -0.0], "a": {"number": 42}}, key="from-python")
    assert tf.delete("from-node")
`);
    const value = await tf.load('from-python');
    assert.deepEqual(value, { z: ['é', true, -0], a: { number: 42 } });
    assert.deepEqual(await tf.keys(), ['from-python']);
    await tf.save(value, { key: 'returned' });
    assert.equal(await tf.delete('from-python'), true);
    python(`
import math, sys
from tokenfold import MissingError, Tokenfold
with Tokenfold(store=True, namespace="project", data_dir=sys.argv[1]) as tf:
    assert tf.keys() == ["returned"]
    value = tf.load("returned")
    assert value == {"z": ["é", True, -0.0], "a": {"number": 42}}
    assert math.copysign(1, value["z"][-1]) == -1
    try:
        tf.load("from-python")
    except MissingError as error:
        assert error.code == "not_found"
    else:
        raise AssertionError("Node deletion was not visible in Python")
    assert tf.delete("returned")
with Tokenfold(store=True, namespace="other", data_dir=sys.argv[1]) as other:
    assert other.load("from-python") == "private"
`);
    assert.deepEqual(await tf.keys(), []);
  } finally {
    tf.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SharedContext refuses an oversized repeated value before encoding', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-handoff-'));
  const tf = new Tokenfold({ store: true, dataDir: dir });
  let value = ['x'.repeat(4608)];
  for (let i = 0; i < 8; i++) value = [value, value];
  const stringify = JSON.stringify;
  t.mock.method(JSON, 'stringify', (candidate, ...args) => {
    assert.notEqual(candidate, value, 'oversized handoff reached JSON encoding');
    return stringify(candidate, ...args);
  });
  try {
    await assert.rejects(tf.save(value), { name: RefusedError.name, code: 'too_large' });
    assert.deepEqual(readdirSync(dir), []);
  } finally {
    tf.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
