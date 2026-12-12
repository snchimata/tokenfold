import { detect as nativeDetect } from './detect.js';
import { InvalidInputError } from './errors.js';
import { native } from './native.js';
import { InputError, TokenfoldError } from './sdk.js';
import { tokenCount, type TokenCount } from './types.js';
import type { CompressionReport } from './cli.js';

export type Encoding = 'o200k_base' | 'cl100k_base';
export type { CompressionReport, TokenCount };

native();

export function detect(textOrBytes: string | Uint8Array): string {
  try { return nativeDetect(textOrBytes); }
  catch (error) {
    if (!(error instanceof InvalidInputError)) throw error;
    throw new InputError('bad_option', 'detector input must be valid text or bytes');
  }
}

export async function count(text: string, options: { encoding?: Encoding } = {}): Promise<TokenCount> {
  if (!options || typeof options !== 'object' || Array.isArray(options) ||
      Reflect.ownKeys(options).some(key => key !== 'encoding')) {
    throw new InputError('bad_option', 'invalid count options');
  }
  const slot = Object.getOwnPropertyDescriptor(options, 'encoding');
  const encoding: unknown = slot?.value === undefined ? 'o200k_base' : slot.value;
  if (typeof text !== 'string' || !text.isWellFormed() || (slot && !('value' in slot)) ||
      (encoding !== 'o200k_base' && encoding !== 'cl100k_base')) {
    throw new InputError('bad_option', 'count needs text and a supported local encoding');
  }
  const addon = native();
  try {
    const wire = JSON.stringify({ format: 'text', scope: 'rendered_text', payload: text });
    return tokenCount(JSON.parse(await addon.count('encoding', encoding, wire)));
  } catch {
    throw new TokenfoldError('internal', 'native count failed');
  }
}

/** Read 1.0 and additive 2.x through the same versioned parser as Python. */
export function parseReport(input: string | Uint8Array): CompressionReport {
  const invalid = () => new InputError('bad_option', 'not a supported compression report');
  let source: string;
  if (typeof input === 'string' && input.isWellFormed()) source = input;
  else if (input instanceof Uint8Array) {
    try { source = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(input); }
    catch { throw invalid(); }
  } else throw invalid();
  const addon = native();
  try {
    return JSON.parse(addon.compressionReportJson(source), (_, value: unknown) => {
      if (typeof value === 'number' && Number.isInteger(value) && !Number.isSafeInteger(value)) throw invalid();
      return value;
    }) as CompressionReport;
  } catch { throw invalid(); }
}
