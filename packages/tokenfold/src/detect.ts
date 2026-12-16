import { InvalidInputError } from './errors.js';
import { native } from './native.js';

/** Return the same content label as `tokenfold detect`, without rewriting the input. */
export function detect(input: string | Uint8Array): string {
  if (typeof input === 'string') {
    if (!input.isWellFormed()) throw new InvalidInputError('detector text is not well-formed Unicode');
    return native().detect(Buffer.from(input, 'utf8'));
  }
  if (!(input instanceof Uint8Array)) throw new InvalidInputError('detector input must be text or bytes');
  // Take a private snapshot: even a SharedArrayBuffer-backed view can be passed here.
  return native().detect(Buffer.from(input));
}
