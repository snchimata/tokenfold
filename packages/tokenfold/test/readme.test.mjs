import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

test('self-contained README examples run against the built SDK', () => {
  const readme = readFileSync(new URL('../README.md', import.meta.url), 'utf8');
  const examples = [...readme.matchAll(/```ts\n([\s\S]*?)\n```/g)].map(match => match[1]);
  assert.equal(examples.length, 6);
  const root = fileURLToPath(new URL('..', import.meta.url));
  const sources = new Map(examples.map((source, i) => [resolve(root, `test/__readme_${i}.mts`), source]));
  const options = { noEmit: true, strict: true, target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.NodeNext, moduleResolution: ts.ModuleResolutionKind.NodeNext, lib: ['lib.es2024.d.ts'] };
  const host = ts.createCompilerHost(options);
  const getSource = host.getSourceFile.bind(host);
  host.getSourceFile = (name, languageVersion, ...args) => sources.has(resolve(name))
    ? ts.createSourceFile(name, sources.get(resolve(name)), languageVersion, true)
    : getSource(name, languageVersion, ...args);
  const diagnostics = ts.getPreEmitDiagnostics(ts.createProgram([...sources.keys()], options, host));
  assert.deepEqual(diagnostics.map(d => ts.flattenDiagnosticMessageText(d.messageText, '\n')), []);
  for (const [index, example] of examples.entries()) {
    const result = ts.transpileModule(example, { reportDiagnostics: true, compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } });
    assert.deepEqual(result.diagnostics, []);
    // Selection needs a separately approved model.
    if (index === 2) continue;
    const scratch = index === 4 ? mkdtempSync(join(tmpdir(), 'tokenfold-readme-')) : undefined;
    try {
      const code = scratch ? result.outputText.replaceAll('".tokenfold/retrieve"', JSON.stringify(scratch)) : result.outputText;
      const output = execFileSync(process.execPath, ['--input-type=module', '--eval', code], {
        cwd: new URL('..', import.meta.url), stdio: 'pipe',
        env: { ...process.env, TOKENFOLD_BINARY_PATH: process.env.TOKENFOLD_TEST_BINARY ?? '' },
      });
      if (scratch) assert.ok(output.length > 0, 'pruning example should retrieve a stored row');
    } finally {
      if (scratch) {
        const target = realpathSync(scratch);
        assert.equal(dirname(target), realpathSync(tmpdir()));
        assert.ok(basename(target).startsWith('tokenfold-readme-'));
        rmSync(target, { recursive: true, force: true });
      }
    }
  }
});
