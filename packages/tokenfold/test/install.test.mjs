import assert from 'node:assert/strict';
import test from 'node:test';
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, mkdirSync, readFileSync, writeFileSync, renameSync, rmSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { pathToFileURL } from 'node:url';

const root=resolve(import.meta.dirname,'../../..');
const facade=join(root,'packages/tokenfold');
const version=JSON.parse(readFileSync(join(facade,'package.json'))).version;
test('native manifests are synchronized, select the correct Linux libc and never compile on install',()=>{
  const pkg=JSON.parse(readFileSync(join(facade,'package.json')));
  for(const platform of ['darwin-x64','darwin-arm64','linux-x64','linux-arm64','linux-x64-musl','linux-arm64-musl','win32-x64']){
    const m=JSON.parse(readFileSync(join(root,'crates/tokenfold-node/npm',platform,'package.json')));
    assert.equal(m.name,`@tokenfold/native-${platform}`);assert.equal(m.version,version);
    assert.equal(pkg.optionalDependencies[m.name],version);assert.equal(m.main,'tokenfold.node');
    assert.equal(m.repository.url,pkg.repository.url);
    assert.equal(m.repository.directory,`crates/tokenfold-node/npm/${platform}`);
    if (platform.startsWith('linux-')) {
      assert.deepEqual(m.libc, [platform.endsWith('-musl') ? 'musl' : 'glibc']);
      assert.deepEqual(m.cpu, [platform.split('-')[1]]);
    }
    assert.equal(m.scripts?.install,undefined);assert.equal(m.scripts?.postinstall,undefined);
  }
  assert.equal(pkg.scripts.install,undefined);assert.equal(pkg.scripts.postinstall,undefined);
});
test('fresh packed install outside checkout: public SDK, CLI launcher, missing addon and installed types', {timeout:120000},()=>{
  const temp=mkdtempSync(join(tmpdir(),'tokenfold-native-install-'));
  try {
    const npm=process.env.npm_execpath ?? join(dirname(process.execPath),'node_modules/npm/bin/npm-cli.js');
    const call=(args,cwd=temp)=>execFileSync(process.execPath,[npm,...args],{cwd,encoding:'utf8',stdio:['ignore','pipe','pipe']});
    const pack=(dir)=>JSON.parse(call(['pack','--json','--ignore-scripts','--pack-destination',temp],dir))[0];
    const musl=process.platform==='linux' && !process.report.getReport().header.glibcVersionRuntime;
    const platform=`${process.platform}-${process.arch}${musl?'-musl':''}`;
    const stage=join(temp,'native');mkdirSync(stage);
    copyFileSync(join(root,'crates/tokenfold-node/npm',platform,'package.json'),join(stage,'package.json'));
    copyFileSync(join(facade,'native/tokenfold.node'),join(stage,'tokenfold.node'));
    copyFileSync(join(root,'LICENSE'),join(stage,'LICENSE'));
    const nativePack=pack(stage),sdkPack=pack(facade);
    assert.ok(nativePack.files.some(f=>f.path==='LICENSE'));
    assert.equal(sdkPack.files.some(f=>f.path.endsWith('.node')),false);
    assert.ok(sdkPack.files.some(f=>f.path==='dist/index.d.ts'));
    const install=join(temp,'installed');mkdirSync(install);
    writeFileSync(join(install,'package.json'),JSON.stringify({private:true,type:'module'}));
    call(['install','--offline','--no-audit','--no-fund','--omit=optional',join(temp,nativePack.filename),join(temp,sdkPack.filename)],install);
    const script=join(install,'smoke.mjs');
    writeFileSync(join(install,'tokenfold.toml'),'[compression]\nformat = "text"\n');
    const runtimeURL=pathToFileURL(join(facade,'test/runtime-fixture.mjs')).href;
    const [gemini]=JSON.parse(readFileSync(join(root,'tests/fixtures/sdk-prepare/gemini.json'),'utf8'));
    writeFileSync(script,`
      import assert from 'node:assert/strict';
      import {existsSync} from 'node:fs';
      import {Tokenfold,prepare,prepareRequestJson,restore,stats} from 'tokenfold';
      import {detect,parseReport} from 'tokenfold/lowlevel';
      await assert.rejects(import('tokenfold/cli'), {code:'ERR_PACKAGE_PATH_NOT_EXPORTED'});
      assert.equal(detect('{"x":1}'),'json');
      assert.equal(detect(Uint8Array.of(0,255)),'binary');
      const result=await prepare('fresh native install',{targetTokens:100,requireTarget:true});
      assert.equal(result.output,'fresh native install');
      assert.equal(await restore(result.output),result.output);
      assert.equal(parseReport(JSON.stringify(result.receipt)).schema_version,'2.2');
      assert.equal(stats().calls,1);
      const gemini=await prepareRequestJson(${JSON.stringify(gemini.call.request)}, {protocol:'gemini_generate'});
      assert.equal(gemini.output,${JSON.stringify(gemini.expected.output)});
      const configured=Tokenfold.fromConfig('tokenfold.toml');
      assert.equal((await configured.prepare('{ "x" : 1 }')).kind,'text');
      configured.close();
      for (const key of ['TOKENFOLD_DATA_DIR','TOKENFOLD_CONFIG_DIR']) assert.equal(existsSync(process.env[key]),false);
      console.log(JSON.stringify({version:${JSON.stringify(version)},node:process.version,core:true}));
    `);
    const cleanEnv={...process.env,PATH:'',TOKENFOLD_BINARY_PATH:join(temp,'must-not-run.exe'),
      TOKENFOLD_COMPRESSION_FORMAT:'',
      TOKENFOLD_DATA_DIR:join(temp,'data'),TOKENFOLD_CONFIG_DIR:join(temp,'config'),TOKENFOLD_SDK_OFF:'0'};
    const output=execFileSync(process.execPath,[script],{cwd:install,env:cleanEnv,encoding:'utf8'});
    assert.equal(JSON.parse(output).core,true);
    const installedPackage=join(install,'node_modules/tokenfold');
    const nodeSection=readFileSync(join(root,'README.md'),'utf8').split('### TypeScript / Node.js')[1]?.split('\n### ')[0];
    for (const [readme,text] of [['root README',nodeSection],
      ['npm README',readFileSync(join(installedPackage,'README.md'),'utf8')]]) {
      const snippet=text?.match(/^```js\r?\n([\s\S]*?)^```/m)?.[1];
      assert.ok(snippet,`${readme} must include its Node quickstart`);
      const result=execFileSync(process.execPath,['--input-type=module','-e',snippet],
        {cwd:install,env:cleanEnv,encoding:'utf8'});
      assert.deepEqual(JSON.parse(result),{answer:42},readme);
    }
    copyFileSync(join(root,'examples/sdk_fit.mjs'),join(install,'example.mjs'));
    execFileSync(process.execPath,['example.mjs'],{cwd:install,env:cleanEnv,stdio:'pipe'});
    for (const name of ['quickstart.mjs','openai_payload.json','api_response.json']) {
      copyFileSync(join(root,'examples',name),join(install,name));
    }
    const quickstart=execFileSync(process.execPath,['quickstart.mjs'],{cwd:install,env:cleanEnv,encoding:'utf8'});
    assert.match(quickstart,/== explicit folded ==/);
    const launcher=join(installedPackage,'bin/tokenfold.js');
    const cli=execFileSync(process.execPath,[launcher,'--version'],{
      cwd:install,env:{...cleanEnv,TOKENFOLD_BINARY_PATH:process.env.TOKENFOLD_TEST_BINARY},encoding:'utf8',
    });
    assert.equal(cli.trim(),`tokenfold ${version}`);
    const descriptor=JSON.parse(readFileSync(join(root,'server.json')));
    const mcpManifest=JSON.parse(readFileSync(join(installedPackage,'package.json')));
    const mcpPackage=descriptor.packages[0];
    assert.equal(mcpManifest.mcpName,descriptor.name);
    assert.equal(mcpManifest.name,mcpPackage.identifier);
    assert.equal(mcpManifest.version,mcpPackage.version);
    const mcp=JSON.parse(execFileSync(process.execPath,[launcher,...mcpPackage.packageArguments.map(a=>a.value)],{
      cwd:install,env:{...cleanEnv,TOKENFOLD_BINARY_PATH:process.env.TOKENFOLD_TEST_BINARY,TOKENFOLD_ANALYTICS_ENABLED:'false',TOKENFOLD_MCP_READ:'0'},
      input:JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/list'})+'\n',encoding:'utf8',
    }));
    assert.ok(mcp.result.tools.some(tool=>tool.name==='tokenfold_compress'));
    assert.ok(mcp.result.tools.every(tool=>tool.name!=='tokenfold_read'));
    // Exercise the wire fixtures against the installed addon, not the checkout copy.
    const suites=['fit.test.mjs','native.test.mjs','parity.test.mjs','sdk-prepare-wire.test.mjs','sdk-wrap-openai.test.mjs','sdk-ledger.test.mjs'];
    for (const name of suites) {
      const source=readFileSync(join(facade,'test',name),'utf8')
        .replaceAll("'../dist/", "'./node_modules/tokenfold/dist/")
        .replaceAll("'./runtime-fixture.mjs'",JSON.stringify(runtimeURL))
        .replaceAll('../../../tests/fixtures/sdk-fit/',pathToFileURL(join(root,'tests/fixtures/sdk-fit')+'/').href)
        .replaceAll('../../../tests/fixtures/sdk-prepare/',pathToFileURL(join(root,'tests/fixtures/sdk-prepare')+'/').href);
      writeFileSync(join(install,name),source);
    }
    const installedSuiteEnv={...cleanEnv};
    delete installedSuiteEnv.NODE_TEST_CONTEXT;
    const installedTests=execFileSync(process.execPath,['--test','--test-concurrency=1','--test-reporter=tap',...suites],{
      cwd:install,env:installedSuiteEnv,encoding:'utf8',stdio:'pipe',
    });
    const packedTestCounts=Object.fromEntries([...installedTests.matchAll(/^# (tests|pass|skipped) (\d+)$/gm)]
      .map(([,key,count])=>[key,Number(count)]));
    assert.ok(packedTestCounts.pass > 0);
    copyFileSync(join(facade,'test/fit-types.ts'),join(install,'fit-types.ts'));
    execFileSync(process.execPath,[join(facade,'node_modules/typescript/bin/tsc'),'--noEmit','--strict','--target','ES2022','--lib','ES2024','--module','NodeNext','--moduleResolution','NodeNext','--typeRoots',join(facade,'node_modules/@types'),'fit-types.ts'],{cwd:install,stdio:'pipe'});
    const addon=join(install,'node_modules/@tokenfold',`native-${platform}`,'tokenfold.node');
    const missingCheck=`
      import assert from 'node:assert/strict';
      for(const specifier of ['tokenfold','tokenfold/lowlevel']){
        await assert.rejects(import(specifier), error => error.constructor === Error && /no CLI fallback/.test(error.message));
      }
    `;
    renameSync(addon,addon+'.held');
    execFileSync(process.execPath,['--input-type=module','-e',missingCheck],{cwd:install,env:cleanEnv});
    renameSync(addon+'.held',addon);
    const installedManifest=join(install,'node_modules/tokenfold/package.json');
    const mismatch=JSON.parse(readFileSync(installedManifest));mismatch.version='0.0.0';writeFileSync(installedManifest,JSON.stringify(mismatch));
    execFileSync(process.execPath,['--input-type=module','-e',missingCheck],{cwd:install,env:cleanEnv});
    console.log(`installed artifact receipts ${JSON.stringify({sdk:sdkPack.integrity,native:nativePack.integrity,packedTestCounts,...JSON.parse(output)})}`);
  } finally { rmSync(temp,{recursive:true,force:true}); }
});
