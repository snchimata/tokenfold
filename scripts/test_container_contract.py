import http.client
import json
import subprocess
import pathlib
import ssl
import sys
import tempfile
import unittest
from contextlib import contextmanager
from queue import Queue
from unittest.mock import patch

ROOT = pathlib.Path(__file__).resolve().parents[1]

class ContainerContract(unittest.TestCase):
    def test_buildx_metadata_binds_the_tested_config_or_oci_index(self):
        smoke = (ROOT / 'scripts/smoke-container.sh').read_text()
        check = smoke.split("$image_id\" <<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        image, other = ('sha256:' + c * 64 for c in 'ab')
        descriptor = {'mediaType': 'application/vnd.oci.image.index.v1+json', 'digest': image}
        build = {'containerimage.digest': image,
                 'buildx.build.provenance': {'buildType': 'https://mobyproject.org/buildkit@v1'}}
        with tempfile.TemporaryDirectory() as scratch:
            path = pathlib.Path(scratch) / 'metadata.json'
            for fields, ok in [
                ({'containerimage.config.digest': other, 'containerimage.digest': other}, False),
                ({'containerimage.config.digest': image, 'containerimage.digest': other}, True),
                ({'containerimage.descriptor': descriptor}, True),
                ({'containerimage.descriptor': descriptor, 'containerimage.config.digest': other}, False),
                ({'containerimage.descriptor': dict(descriptor, digest=other)}, False),
                ({'containerimage.descriptor': descriptor, 'buildx.build.provenance': {}}, False),
                ({}, False),
            ]:
                with self.subTest(fields=fields):
                    path.write_text(json.dumps({**build, **fields}))
                    result = subprocess.run([sys.executable, '-I', '-c', check, str(path), image],
                                            capture_output=True)
                    self.assertEqual(result.returncode == 0, ok, result.stderr)

    def test_image_smoke_requires_pre_http_tls_refusal_and_scoped_ca_success(self):
        import smoke_container_https as smoke

        for status, refusal, success in (
            (502, [('tls', 'TLSV1_ALERT_UNKNOWN_CA')], True),
            (502, [('tls', 'UNEXPECTED_EOF_WHILE_READING')], True),
            (502, [('tls', 'UNEXPECTED_EOF_WHILE_READING'), ('http', 'GET', '/v1/models')], False),
            (502, [('tls', 'WRONG_VERSION_NUMBER')], False),
            (200, [('tls', 'UNEXPECTED_EOF_WHILE_READING')], False),
        ):
            with self.subTest(status=status, refusal=refusal):
                events = Queue()

                @contextmanager
                def fixture(_ca):
                    yield 12345, events

                def exchange(_image, _name, _port, ca=None):
                    if ca is None:
                        for event in refusal:
                            events.put(event)
                        return status, b''
                    events.put(('http', 'GET', '/v1/models'))
                    return 200, smoke.BODY

                with patch.object(smoke, 'https_fixture', fixture), patch.object(smoke, 'proxy_exchange', exchange):
                    if success:
                        smoke.main('fixture-image', 'fixture-container')
                    else:
                        with self.assertRaisesRegex(RuntimeError, 'before HTTP'):
                            smoke.main('fixture-image', 'fixture-container')

    @unittest.skipUnless(sys.platform == 'linux', 'the rehearsal verifies Linux TLS alert delivery')
    def test_https_fixture_distinguishes_rejected_chain_from_forwarded_request(self):
        from smoke_container_https import https_fixture

        with tempfile.TemporaryDirectory() as scratch:
            ca = pathlib.Path(scratch) / 'ca.pem'
            with https_fixture(ca) as (port, events):
                def get(context):
                    client = http.client.HTTPSConnection(
                        '127.0.0.1', port, context=context, timeout=3,
                    )
                    try:
                        client.request('GET', '/v1/models')
                        response = client.getresponse()
                        return response.status, response.read()
                    finally:
                        client.close()

                with self.assertRaises(ssl.SSLCertVerificationError):
                    get(ssl.create_default_context())
                self.assertEqual(events.get(timeout=3), ('tls', 'TLSV1_ALERT_UNKNOWN_CA'))
                self.assertTrue(events.empty())

                self.assertEqual(get(ssl.create_default_context(cafile=ca)), (200, b'{"data":[]}'))
                self.assertEqual(events.get(timeout=3), ('http', 'GET', '/v1/models'))
                self.assertTrue(events.empty())

    def test_image_is_scratch_nonroot_and_has_healthcheck(self):
        dockerfile = (ROOT / 'Dockerfile').read_text(encoding='utf-8')
        self.assertIn('FROM scratch', dockerfile)
        self.assertIn('USER 65532:65532', dockerfile)
        self.assertIn('TOKENFOLD_DATA_DIR=/data', dockerfile)
        self.assertIn('COPY --chown=65532:65532 data/ /data/', dockerfile)
        self.assertIn('COPY --chown=65532:65532 tokenfold tokenfold-proxy /usr/local/bin/', dockerfile)
        self.assertIn('HEALTHCHECK', dockerfile)
        self.assertIn('"--healthcheck", "--bind", "0.0.0.0:8787"', dockerfile)
        self.assertIn('ENTRYPOINT ["/usr/local/bin/tokenfold-proxy"]', dockerfile)
        self.assertIn('CMD ["--bind", "0.0.0.0:8787", "--allow-non-loopback-bind"]', dockerfile)
        self.assertNotIn('--allow-unauthenticated-bind', dockerfile)

    def test_compose_requires_token_and_publishes_only_loopback(self):
        compose = (ROOT / 'examples/docker-compose.yml').read_text(encoding='utf-8')
        self.assertIn('127.0.0.1:8787:8787', compose)
        self.assertIn('${TOKENFOLD_PROXY_TOKEN:?', compose)
        self.assertIn('${TOKENFOLD_PROXY_UPSTREAM:?', compose)
        self.assertIn('${TOKENFOLD_IMAGE:?', compose)
        self.assertIn('tokenfold-data:/data', compose)
        self.assertNotIn('--allow-unauthenticated-bind', compose)

if __name__ == '__main__':
    unittest.main()
