import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import { detect } from '../dist/lowlevel.js';
import { InputError } from '../dist/index.js';

const corpus = new URL("../../../crates/tokenfold-core/tests/fixtures/detector-corpus.jsonl", import.meta.url);

test("native detection matches the CLI and installed Python over the detector corpus", () => {
  const binary = process.env.TOKENFOLD_TEST_BINARY;
  assert.ok(binary, "TOKENFOLD_TEST_BINARY must point to the CLI under test");
  const rows = readFileSync(corpus, "utf8").trimEnd().split(/\r?\n/).map(line => JSON.parse(line));
  const python = process.env.TOKENFOLD_TEST_PARITY_PYTHON;
  const fromPython = python ? JSON.parse(execFileSync(python, ["-I", "-c", `
import json, sys; from tokenfold import lowlevel as tokenfold
rows = json.load(sys.stdin.buffer)
print(json.dumps([tokenfold.detect(data if isinstance(data, str) else bytes(data))
                  for _, _, data in rows]))
`], { input: JSON.stringify(rows), encoding: "utf8" })) : undefined;
  if (fromPython) assert.equal(fromPython.length, rows.length);
  for (const [index, [expected, name, data]] of rows.entries()) {
    const bytes = typeof data === "string" ? Buffer.from(data, "utf8") : Uint8Array.from(data);
    const actual = detect(bytes);
    if (typeof data === "string") assert.equal(detect(data), actual, name);
    const cli = execFileSync(binary, ["detect"], { input: bytes, encoding: "utf8" }).trimEnd();
    assert.equal(actual, cli, name);
    if (fromPython) assert.equal(fromPython[index], cli, name);
    assert.ok(actual === expected || (expected === "code" && actual.startsWith("code:")), name);
  }
});

test("detection preserves bytes and rejects unsupported inputs", () => {
  const parent = Uint8Array.of(0, 0xff, 123, 125, 0);
  assert.equal(detect(parent.subarray(2, 4)), "json");
  assert.equal(detect(parent), "binary");
  const shared = new Uint8Array(new SharedArrayBuffer(2));
  shared.set([0, 0xff]);
  assert.equal(detect(shared), "binary");
  for (const invalid of [null, [0, 255], new DataView(parent.buffer), "\ud800"]) {
    assert.throws(() => detect(invalid), InputError);
  }
});
