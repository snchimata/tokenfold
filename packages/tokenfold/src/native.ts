import { createRequire } from 'node:module';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export interface NativeCancellation { cancel(): void; cancelPreparation(): boolean; readonly started: boolean }
export interface NativeFit {
  readonly action: string;
  checkCancelled(): void;
  step(count?: string, counterId?: string): Promise<string>;
  onScore(callback: (error: Error | null) => void): void;
  finish(): void;
}
export interface NativeClient {
  begin(source: string, options: string, cancel: NativeCancellation): Promise<NativeFit>;
  close(): Promise<void>;
  warmup(callback: (error: Error | null) => void): void;
}
export interface NativeSdkClient {
  prepareJson(wire: string, cancellation?: NativeCancellation): Promise<string>;
  prepareRequestJson(wire: string, cancellation?: NativeCancellation): Promise<string>;
  protectionUnitsJson(wire: string, wrapper: boolean, stepped: boolean): string;
  validateWrapperOptionsJson(wire: string): string;
  prepareWrapperJson(wire: string): string;
  beginPrepare(wire: string, counterId: string, request: boolean): Promise<NativeSdkPreparation>;
  restoreJson(wire: string): Promise<string>;
  handoffJson(wire: string): Promise<string>;
  statsJson(since?: string): string;
  doctorJson(facts: string): Promise<string>;
  close(): void;
}
interface NativeSdkPreparation {
  action(): Promise<string>;
  step(reply: string): Promise<string>;
  finish(cancellation?: NativeCancellation): Promise<string>;
}
interface Addon {
  version(): string;
  NativeCancellation: new () => NativeCancellation;
  NativeClient: new (config: string | undefined, capacity: number, timeout: number) => NativeClient;
  _SdkClient: new (options: string) => NativeSdkClient;
  _sdkRetrieveToolJson(protocol: string): string | null | undefined;
  receiptJson(source: string): string;
  compressionReportJson(source: string): string;
  measurementEventJson(source: string): string;
  detect(payload: Buffer): string;
  count(kind: string, value: string, source: string): Promise<string>;
}
let addon: Addon | undefined;
export function native(): Addon {
  if (addon) return addon;
  const require = createRequire(import.meta.url);
  const musl = process.platform === 'linux'
    && !(process.report.getReport() as {header?: {glibcVersionRuntime?: string}}).header?.glibcVersionRuntime;
  const platform = `${process.platform}-${process.arch}${musl ? '-musl' : ''}`;
  const supported = ['linux-x64', 'linux-arm64', 'linux-x64-musl', 'linux-arm64-musl',
    'darwin-x64', 'darwin-arm64', 'win32-x64'];
  try {
    if (!supported.includes(platform)) throw Error();
    const local = fileURLToPath(new URL('../native/tokenfold.node', import.meta.url));
    const loaded: Addon = require(existsSync(local) ? local : `@tokenfold/native-${platform}`);
    if (loaded.version() !== require('../package.json').version) throw Error();
    addon = loaded;
    return loaded;
  } catch {
    throw new Error(`Install tokenfold with its matching @tokenfold/native-${platform} optional package on a supported Node >=22 platform; no CLI fallback is used.`);
  }
}
