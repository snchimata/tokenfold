import http.client
import pathlib
import ssl
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]

class ContainerContract(unittest.TestCase):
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
