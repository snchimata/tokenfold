"""Offline contract for the published native archive installers."""

import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent.parent
TAG = "v0.7.0-rc.1"
BASE = f"https://github.com/snchimata/tokenfold/releases/download/{TAG}/"
BASH = shutil.which("bash") if os.name != "nt" else str(
    Path(subprocess.check_output(["git", "--exec-path"], text=True).strip()).parents[2] / "bin/bash.exe"
)
POWERSHELL = (shutil.which("powershell") or shutil.which("pwsh")) if os.name == "nt" else None

BASH_RUNNER = r'''
uname() { case "$1" in -s) echo "$FIXTURE_SYSTEM";; -m) echo "$FIXTURE_ARCH";; *) return 91;; esac; }
curl() {
    [[ $1 == -q ]] || return 94
    if [[ $2 == --version ]]; then printf 'curl %s test\n' "$FIXTURE_CURL_VERSION"; return; fi
    local url= out=
    while (( $# )); do
        case "$1" in --output) out=$2; shift;; https://*) url=$1;; esac; shift
    done
    [[ $url == "$FIXTURE_BASE"SHA256SUMS || $url == "$FIXTURE_BASE""$FIXTURE_ARCHIVE" ]] || return 92
    cp "$FIXTURE_REMOTE/${url##*/}" "$out"
}
gh() {
    [[ $1 == attestation && $2 == verify && " $* " == *" --repo snchimata/tokenfold "* &&
       " $* " == *" --hostname github.com "* && " $* " == *" --deny-self-hosted-runners "* &&
       " $* " == *" --source-ref refs/tags/$FIXTURE_TAG "* &&
       " $* " == *" --signer-workflow snchimata/tokenfold/.github/workflows/release.yml "* ]] || return 93
    return "$FIXTURE_ATTEST_RESULT"
}
mv() {
    if [[ $FIXTURE_PUBLISH_RACE == 1 ]]; then
        local dir="${@: -1}$FIXTURE_TAG"
        mkdir -- "$dir"
        printf 'keep me' > "$dir/user-file"
    fi
    command mv "$@"
}
root=$FIXTURE_TARGET
if command -v cygpath >/dev/null; then root=$(cygpath -u "$root"); fi
source "$FIXTURE_INSTALLER" "$FIXTURE_INPUT_TAG" "$root"
'''

POWERSHELL_RUNNER = r'''
$ErrorActionPreference = 'Stop'
function tar.exe { throw 'Expected Windows system tar, not a shadowed command' }
function curl.exe {
    if ($args[0] -cne '-q') { throw 'incorrect curl configuration' }
    if ($args[1] -ceq '--version') { "curl $env:FIXTURE_CURL_VERSION test"; $global:LASTEXITCODE = 0; return }
    $url = $args[-1]; $out = $args[1 + [array]::IndexOf($args, '--output')]
    if ($url -cne ($env:FIXTURE_BASE + 'SHA256SUMS') -and
        $url -cne ($env:FIXTURE_BASE + $env:FIXTURE_ARCHIVE)) { throw 'unapproved fixture URL' }
    Copy-Item -LiteralPath (Join-Path $env:FIXTURE_REMOTE (($url -split '/')[-1])) -Destination $out
    $global:LASTEXITCODE = 0
}
function gh {
    $all = ' ' + ($args -join ' ') + ' '
    if ($env:GH_PROMPT_DISABLED -cne '1' -or $args[0] -cne 'attestation' -or $args[1] -cne 'verify' -or
        !$all.Contains(' --repo snchimata/tokenfold ') -or
        !$all.Contains(' --hostname github.com ') -or !$all.Contains(' --deny-self-hosted-runners ') -or
        !$all.Contains(" --source-ref refs/tags/$env:FIXTURE_TAG ") -or
        !$all.Contains(' --signer-workflow snchimata/tokenfold/.github/workflows/release.yml ')) {
        throw 'unapproved fixture attestation command'
    }
    $global:LASTEXITCODE = [int]$env:FIXTURE_ATTEST_RESULT
}
$env:GH_PROMPT_DISABLED = 'prior-value'
try { & $env:FIXTURE_INSTALLER -Tag $env:FIXTURE_INPUT_TAG -InstallRoot $env:FIXTURE_TARGET }
finally { if ($env:GH_PROMPT_DISABLED -cne 'prior-value') { throw 'GH_PROMPT_DISABLED was not restored' } }
'''


class NativeInstallers(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="tf-install-test-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.runners = []
        bash = self.root / "probe.sh"
        if BASH and Path(BASH).is_file():
            bash.write_text(BASH_RUNNER, encoding="ascii", newline="\n")
            self.runners.append(("sh", [BASH, bash.as_posix()], "x86_64-unknown-linux-musl", ""))
        if POWERSHELL:
            ps = self.root / "probe.ps1"
            ps.write_text(POWERSHELL_RUNNER, encoding="ascii")
            self.runners.append(("ps1", [POWERSHELL, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", str(ps)], "x86_64-pc-windows-msvc", ".exe"))
        if not self.runners:
            self.skipTest("no supported installer shell")

    def run_case(self, runner, work, *, corrupt=None, tag=TAG, release_tag=TAG,
                 arch="x86_64", system="Linux", again=False, race=False):
        shell, command, target, ext = runner
        work.mkdir(exist_ok=True)
        remote = work / f"remote-{release_tag}"
        remote.mkdir(exist_ok=True)
        archive = remote / f"tokenfold-{target}.tar.gz"
        prefix = (b"" if ext else b"#!/bin/sh\n") + release_tag.encode("ascii") + b"\n"
        binaries = {f"tokenfold{ext}": prefix + b"fixture CLI\x00\x01",
                    f"tokenfold-proxy{ext}": prefix + b"fixture proxy\x00\x02"}
        if not again:
            with tarfile.open(archive, "w:gz", format=tarfile.USTAR_FORMAT) as tar:
                for name, body in binaries.items():
                    member = tarfile.TarInfo(name)
                    member.size = len(body)
                    member.mode = 0o755
                    if corrupt == "link" and name.startswith("tokenfold-proxy"):
                        member.type = tarfile.SYMTYPE
                        member.linkname = f"tokenfold{ext}"
                        member.size = 0
                        tar.addfile(member)
                    else:
                        tar.addfile(member, io.BytesIO(body))
                if corrupt == "extra":
                    tar.addfile(tarfile.TarInfo("extra-unverified-file"))
                if corrupt == "traversal":
                    tar.addfile(tarfile.TarInfo("../unexpected"))
                if corrupt == "member_duplicate":
                    tar.addfile(tarfile.TarInfo(f"tokenfold{ext}"))
            if corrupt == "gzip":
                archive.write_bytes(b"not a gzip archive")
            digest = hashlib.sha256(archive.read_bytes()).hexdigest() if corrupt != "hash" else "0" * 64
            row = f"{digest}  {archive.name}\n"
            if corrupt == "row":
                row = row.rstrip() + " extra-column\n"
            (remote / "SHA256SUMS").write_text(row * (2 if corrupt == "duplicate" else 1), encoding="ascii")
        destination = work / "install"
        env = {**os.environ, "FIXTURE_REMOTE": remote.as_posix(), "FIXTURE_BASE": BASE.replace(TAG, release_tag),
               "TAR_OPTIONS": "--invalid-ambient-installer-option",
               "FIXTURE_ARCHIVE": archive.name, "FIXTURE_TARGET": destination.as_posix(),
               "FIXTURE_TAG": release_tag, "FIXTURE_INPUT_TAG": tag, "FIXTURE_ARCH": arch, "FIXTURE_SYSTEM": system,
               "FIXTURE_ATTEST_RESULT": "1" if corrupt == "attestation" else "0",
               "FIXTURE_CURL_VERSION": "8.3.0" if corrupt == "curl" else "8.4.0",
               "FIXTURE_PUBLISH_RACE": "1" if race else "0",
               "FIXTURE_INSTALLER": (ROOT / f"install.{shell}").as_posix()}
        result = subprocess.run(command, env=env, cwd=work, capture_output=True, text=True, timeout=30)
        return result, destination / release_tag, binaries

    def test_installs_exact_pair_and_does_not_clobber_existing_files(self):
        for runner in self.runners:
            with self.subTest(shell=runner[0]):
                work = self.root / f"{runner[0]} install space"
                result, destination, binaries = self.run_case(runner, work)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual({p.name: p.read_bytes() for p in destination.iterdir()}, binaries)
                before = {p.name: p.stat().st_mtime_ns for p in destination.iterdir()}
                again, _, _ = self.run_case(runner, work, again=True)
                self.assertEqual(again.returncode, 0, again.stderr)
                self.assertEqual({p.name: p.stat().st_mtime_ns for p in destination.iterdir()}, before)
                (destination / "user-file").write_text("keep me")
                refused, _, _ = self.run_case(runner, work, again=True)
                self.assertNotEqual(refused.returncode, 0, refused.stdout)
                self.assertEqual((destination / "user-file").read_text(), "keep me")
                self.assertEqual({p.name: p.read_bytes() for p in destination.iterdir() if p.name in binaries}, binaries)

    def test_prior_release_staging_requires_older_verified_bytes(self):
        import runpy

        stage_previous = runpy.run_path(
            str(ROOT / "scripts" / "smoke-native-install.py")
        )["stage_previous"]
        old = self.root / "public-cli"
        old.write_bytes(b"previous native CLI")
        pin = hashlib.sha256(old.read_bytes()).hexdigest()
        install = self.root / "install"
        for version, digest in [("v0.6.2", pin), ("v0.6.3", pin),
                                ("v0.6.1-rc.1", pin), ("v0.6.1", "0" * 64)]:
            with self.subTest(version=version, digest=digest):
                with self.assertRaises(ValueError):
                    stage_previous(install, ".exe", "0.6.2", (version, old, digest))
                self.assertFalse(install.exists())
        previous = stage_previous(install, ".exe", "0.6.2", ("v0.6.1", old, pin))
        self.assertEqual(previous, install / "v0.6.1" / "tokenfold.exe")
        self.assertEqual(previous.read_bytes(), old.read_bytes())

    def test_version_upgrade_preserves_the_previous_pair(self):
        previous = "v0.6.2"
        for runner in self.runners:
            with self.subTest(shell=runner[0]):
                work = self.root / f"{runner[0]}-upgrade"
                old_install, old_root, old_bytes = self.run_case(
                    runner, work, tag=previous, release_tag=previous)
                self.assertEqual(old_install.returncode, 0, old_install.stderr)
                failure, failed_root, _ = self.run_case(runner, work, corrupt="hash")
                self.assertNotEqual(failure.returncode, 0, failure.stdout)
                self.assertFalse(failed_root.exists())
                upgrade, new_root, new_bytes = self.run_case(runner, work)
                self.assertEqual(upgrade.returncode, 0, upgrade.stderr)
                self.assertNotEqual(old_bytes, new_bytes)
                self.assertEqual({p.name: p.read_bytes() for p in old_root.iterdir()}, old_bytes)
                self.assertEqual({p.name: p.read_bytes() for p in new_root.iterdir()}, new_bytes)
                self.assertEqual({p.name for p in old_root.parent.iterdir()}, {previous, TAG})

    def test_refuses_unverified_or_unexpected_assets_without_installing(self):
        errors = {"hash": "SHA-256", "duplicate": "checksum", "row": "checksum", "extra": "archive",
                  "member_duplicate": "archive", "traversal": "archive", "link": "archive", "gzip": "archive",
                  "attestation": "attestation", "curl": "curl 8.4"}
        for runner in self.runners:
            for case, error in errors.items():
                with self.subTest(shell=runner[0], case=case):
                    result, destination, _ = self.run_case(runner, self.root / f"{runner[0]}-{case}", corrupt=case)
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(error.casefold(), result.stderr.casefold())
                    self.assertFalse(destination.parent.exists())

    def test_bash_publish_never_nests_under_a_competing_version_directory(self):
        runner = next((item for item in self.runners if item[0] == "sh"), None)
        if not runner:
            self.skipTest("no Bash")
        result, destination, _ = self.run_case(runner, self.root / "publish-race", race=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual({p.name: p.read_text() for p in destination.iterdir()}, {"user-file": "keep me"})
        self.assertEqual(list(destination.parent.iterdir()), [destination])

    def test_bash_respects_an_existing_version_lock(self):
        runner = next((item for item in self.runners if item[0] == "sh"), None)
        if not runner:
            self.skipTest("no Bash")
        work = self.root / "held-lock"
        lock = work / "install" / f".tokenfold-lock-{TAG}"
        lock.mkdir(parents=True)
        (lock / "held").write_text("keep me")
        result, destination, _ = self.run_case(runner, work)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("lock", result.stderr.lower())
        self.assertFalse(destination.exists())
        self.assertEqual((lock / "held").read_text(), "keep me")

    def test_bash_selects_the_other_three_official_release_targets(self):
        runner = next((item for item in self.runners if item[0] == "sh"), None)
        if not runner:
            self.skipTest("no Bash")
        for system, arch, target in [("Linux", "aarch64", "aarch64-unknown-linux-musl"),
                                     ("Darwin", "x86_64", "x86_64-apple-darwin"),
                                     ("Darwin", "arm64", "aarch64-apple-darwin")]:
            with self.subTest(target=target):
                variant = (*runner[:2], target, "")
                result, destination, _ = self.run_case(variant, self.root / target, arch=arch, system=system)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue((destination / "tokenfold-proxy").is_file())

    def test_rejects_nonversion_tags_and_unsupported_architecture(self):
        for runner in self.runners:
            with self.subTest(shell=runner[0]):
                result, destination, _ = self.run_case(runner, self.root / runner[0], tag="latest")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("tag", result.stderr.lower())
                self.assertFalse(destination.parent.exists())
                if runner[0] == "sh":
                    result, destination, _ = self.run_case(runner, self.root / "unsupported", arch="unqualified")
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn("unsupported", result.stderr.lower())
                    self.assertFalse(destination.parent.exists())


if __name__ == "__main__":
    unittest.main()
