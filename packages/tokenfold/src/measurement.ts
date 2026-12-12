import { InvalidInputError, nativeError } from './errors.js';
import { native } from './native.js';
import type { JsonObject } from './types.js';

/** Read the JSON payload of a 1.x provider measurement event. */
export function parseMeasurementEvent(input: string | Uint8Array): JsonObject {
  let json: string;
  if (typeof input === 'string') {
    if (!input.isWellFormed()) throw new InvalidInputError('measurement event is not well-formed Unicode');
    json = input;
  } else if (input instanceof Uint8Array) {
    try { json = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(input); }
    catch { throw new InvalidInputError('measurement event is not UTF-8'); }
  } else throw new InvalidInputError('measurement event must be a string or bytes');
  try {
    return JSON.parse(native().measurementEventJson(json), (_, value: unknown) => {
      if (typeof value === 'number' && !Number.isSafeInteger(value)) {
        throw new InvalidInputError('measurement event contains an integer outside the JavaScript safe range');
      }
      return value;
    }) as JsonObject;
  } catch (cause) { throw nativeError(cause); }
}
