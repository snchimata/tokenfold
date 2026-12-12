// Prepare checked JSON locally; the application decides whether to send it.
import { prepare } from 'tokenfold';

const decision = await prepare({ answer: 42, source: 'example' }, { targetTokens: 32, requireTarget: true });
if (decision.output !== '{"answer":42,"source":"example"}') throw Error('Unexpected payload');
console.log(decision.output);
console.log(JSON.stringify(decision.receipt));
