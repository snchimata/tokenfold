"""Exercise the shipped Compose file with the already built rehearsal image."""

from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory


def probe(token, expected):
    client = HTTPConnection("127.0.0.1", 8787, timeout=5)
    try:
        headers = {"X-TokenFold-Proxy-Token": token} if token else {}
        client.request("GET", "/health", headers=headers)
        actual = client.getresponse().status
        if actual != expected:
            raise RuntimeError(f"Compose /health: expected {expected}, got {actual}")
    finally:
        client.close()


def main(image):
    project = "tokenfold-smoke-" + secrets.token_hex(8)
    token = secrets.token_hex(24)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("COMPOSE_", "TOKENFOLD_"))}
    env.update(COMPOSE_DISABLE_ENV_FILE="1", TOKENFOLD_IMAGE=image,
               TOKENFOLD_PROXY_UPSTREAM="http://127.0.0.1:1", TOKENFOLD_PROXY_TOKEN=token)
    recipe = Path(__file__).resolve().parents[1] / "examples/docker-compose.yml"
    compose = ["docker", "compose", "-p", project, "-f", str(recipe)]

    def run(*args, data=None):
        return subprocess.run(args, env=env, input=data, check=True, timeout=110,
                              stdout=subprocess.PIPE).stdout.decode().strip()

    image_id = run("docker", "image", "inspect", "--format", "{{.Id}}", image)
    denied = subprocess.run([*compose, "config", "-q"], capture_output=True, timeout=20,
                            env={**env, "TOKENFOLD_PROXY_TOKEN": ""})
    if not denied.returncode or b"TOKENFOLD_PROXY_TOKEN" not in denied.stderr:
        raise RuntimeError("Compose must reject an empty token")

    def start():
        run(*compose, "up", "--pull", "never", "--no-build", "--force-recreate",
            "--wait", "--wait-timeout", "75")
        cid = run(*compose, "ps", "-q", "tokenfold")
        info = json.loads(run("docker", "inspect", cid))[0]
        if (info["Image"] != image_id or not info["HostConfig"]["ReadonlyRootfs"]
                or info["State"]["Health"]["Status"] != "healthy"
                or info["NetworkSettings"]["Ports"].get("8787/tcp") != [
                    {"HostIp": "127.0.0.1", "HostPort": "8787"}]):
            raise RuntimeError("Compose image, health, root filesystem or binding mismatch")
        probe(None, 401)
        probe("wrong", 401)
        probe(token, 200)
        return cid

    try:
        first = start()
        marker = "/data/compose-check.json"
        payload = json.dumps({"fixture": project}).encode()
        run("docker", "exec", "-i", first, "/usr/local/bin/tokenfold", "compress",
            "--format", "json", "--output", marker, data=payload)
        second = start()
        if first == second:
            raise RuntimeError("Compose did not recreate the service")
        with TemporaryDirectory() as temp:
            saved = Path(temp) / "saved.json"
            run("docker", "cp", f"{second}:{marker}", str(saved))
            if json.loads(saved.read_bytes()) != json.loads(payload):
                raise RuntimeError("Data did not survive container replacement")
    finally:
        run(*compose, "down", "--volumes", "--timeout", "10")
    print(f"Compose passed: {image_id}, authenticated loopback, read-only root, persistent data")


if __name__ == "__main__":
    main(sys.argv[1])
