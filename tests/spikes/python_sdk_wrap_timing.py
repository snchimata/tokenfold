"""Serial optional benchmark of the real Python wrapper, without network I/O."""

import argparse
import json
import math
import subprocess
import sys
from time import perf_counter

import anthropic
import httpx2
import openai

from python_provider_wrap_check import BASE, KEY, fake_transport
from python_sdk_wrap_native_check import anthropic_turn, chat_turn, prewarm, response_turn
from tokenfold._provider_wrap import _INLINE_BYTES, _Projection
from tokenfold._sdk import Tokenfold, _wire


CASES = {
    "openai_chat": (chat_turn, ("messages", 1, "content")),
    "openai_responses": (response_turn, ("input", 1, "output")),
    "anthropic_messages": (anthropic_turn, ("messages", 1, "content", 0, "content")),
}
ROW = '{ "id": 123, "text": "sample, with clear cuts, and values.", "items": [1, 2, 3] }'


def at(body, path):
    for slot in path:
        body = body[slot]
    return body


def fixture(protocol, skeleton_limit):
    make_call, path = CASES[protocol]
    original = make_call()

    def fill(rows):
        text = '{ "rows" : [ ' + ', '.join([ROW] * rows) + ' ] }'
        at(original, path[:-1])[path[-1]] = text
        request = _Projection(None).request(protocol, original)
        return len(_wire(request).encode('utf-8'))

    low, high = 1, skeleton_limit // len(ROW) + 1
    while low < high:
        middle = (low + high + 1) // 2
        if fill(middle) <= skeleton_limit:
            low = middle
        else:
            high = middle - 1
    size = fill(low)
    baseline = at(original, path)
    golden = json.dumps(json.loads(baseline), separators=(',', ':'))
    return original, path, baseline, golden, size


def measure(protocol, size, repeats, *, cold=False):
    args, path, baseline, golden, skeleton_bytes = fixture(protocol, size)
    sent, elapsed, outcomes = [], [], []
    mock = fake_transport(sent)
    started = 0.0

    def reply(request):
        elapsed.append((perf_counter() - started) * 1000)
        return mock.handle_request(request)

    provider = anthropic.Anthropic if protocol == 'anthropic_messages' else openai.OpenAI
    with Tokenfold() as tf, httpx2.Client(transport=httpx2.MockTransport(reply), trust_env=False) as http:
        wrapped = tf.wrap(provider(api_key=KEY, base_url=BASE, http_client=http, max_retries=0))
        if protocol == 'openai_chat':
            method = wrapped.chat.completions.create
        elif protocol == 'openai_responses':
            method = wrapped.responses.create
        else:
            method = wrapped.messages.create
        if not cold:
            prewarm()
        for _ in range(repeats):
            started = perf_counter()
            method(**args)
            assert len(sent) == 1, 'wrapper must not add provider sends'
            actual = at(sent.pop()[1], path)
            if actual == golden:
                outcomes.append('golden')
            elif actual == baseline:
                outcomes.append('original')
            else:
                raise AssertionError('wrapper sent neither the golden nor the original text')
        assert at(args, path) == baseline, 'wrapper mutated caller-owned data'
        stats = tf.stats()
        if cold and outcomes == ['original']:
            assert stats.tokens_before == stats.tokens_after == stats.exact_calls == 0
            assert any(stats.skips.get(reason, 0) == 1 for reason in ('count_unavailable', 'deadline'))
        return {
            'protocol': protocol, 'skeleton_bytes': skeleton_bytes, 'outcomes': sorted(set(outcomes)),
            ('before_send_ms' if cold else 'p95_ms'): round(sorted(elapsed)[math.ceil(.95 * len(elapsed)) - 1], 3),
            'inline_cap': stats.skips.get('inline_cap', 0),
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cold-child', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--cold-repeats', type=int, default=3)
    parser.add_argument('--warm-repeats', type=int, default=21)
    args = parser.parse_args()
    if args.cold_child:
        print(json.dumps(measure('openai_chat', 8 * 1024, 1, cold=True)))
        return
    if args.cold_repeats < 1 or args.warm_repeats < 1:
        parser.error('sample counts must be positive')

    cold = [json.loads(subprocess.check_output([sys.executable, __file__, '--cold-child'], text=True))
            for _ in range(args.cold_repeats)]
    warm = [measure(protocol, size, args.warm_repeats) for protocol in CASES
            for size in (8 * 1024, _INLINE_BYTES)]
    cap = measure('openai_chat', _INLINE_BYTES + 1024, 1)
    print(json.dumps({'cold': cold, 'warm': warm, 'over_cap': cap}, indent=2))
    assert all(row['outcomes'] == ['golden'] for row in warm), 'warm calls did not all send the golden'
    assert cap['outcomes'] == ['original'] and cap['inline_cap'] == 1, 'inline cap did not preserve the request'
    assert max(row['p95_ms'] for row in warm) < 50, 'warm p95 missed the 50 ms target'
    assert max(row['before_send_ms'] for row in cold) < 50, 'cold entry missed the 50 ms target'


if __name__ == '__main__':
    main()
