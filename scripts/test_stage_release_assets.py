"""Exercise the public release inventory without building or publishing artifacts."""
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("stage-release-assets.py")
VERSION = "0.7.0-beta.1"
PROXY = b"fixture:proxy"
TARGETS = (
    ("x86_64-apple-darwin", "darwin-x64"),
    ("aarch64-apple-darwin", "darwin-arm64"),
    ("x86_64-unknown-linux-musl", "linux-x64"),
    ("aarch64-unknown-linux-musl", "linux-arm64"),
    ("x86_64-pc-windows-msvc", "win32-x64"),
)


class StageAssets(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dist = Path(temporary.name) / "dist"
        self.out = Path(temporary.name) / "release"
        self.expected = {"SHA256SUMS"}
        for target, platform in TARGETS:
            folder = f"tokenfold-{target}"
            extension = ".exe" if platform.startswith("win32") else ""
            cli_name = folder + extension
            self.asset(folder, cli_name, checksum=True, public=False)
            (self.dist / folder / f"tokenfold-proxy-{target}{extension}.sha256").write_text(
                f"{hashlib.sha256(PROXY).hexdigest()}  tokenfold-proxy{extension}\n"
            )
            self.write_cli_archive(target, [
                ("tokenfold" + extension, (self.dist / folder / cli_name).read_bytes()),
                ("tokenfold-proxy" + extension, PROXY),
            ])
            addon = f"tokenfold-native-{platform}-{VERSION}.tgz"
            self.asset(f"sdk-native-{target.replace('-musl', '-gnu')}", addon, checksum=True, public=False)
            if target.endswith("-musl"):
                name = f"tokenfold-native-{platform}-musl-{VERSION}.tgz"
                self.asset(f"sdk-native-{target}", name, checksum=True, public=False)
        for arch in ("x86_64", "aarch64"):
            name = f"tokenfold-{VERSION}-anylinux-{arch}.AppImage"
            self.asset(f"tokenfold-anylinux-{arch}", name, checksum=True)
            image = self.dist / f"tokenfold-anylinux-{arch}" / name
            data = image.read_bytes()
            zsync = image.with_suffix(".AppImage.zsync")
            zsync.write_bytes(
                (f"zsync: 0.6.2\nFilename: {name}\nBlocksize: 2048\n"
                 f"Length: {len(data)}\nHash-Lengths: 1,2,3\nURL: {name}\n"
                 f"SHA-1: {hashlib.sha1(data).hexdigest()}\n\n").encode() + b"\x00" * 5
            )
            self.write_checksum(zsync)
            self.expected.add(name + ".zsync")
        self.asset("sbom", "tokenfold-sboms.tar.gz")
        self.write_bundle()

    @staticmethod
    def write_checksum(path):
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        path.with_name(path.name + ".sha256").write_text(f"{digest}  {path.name}\n")

    def write_cli_archive(self, target, members, *, mode=0o755):
        filename = f"tokenfold-{target}.tar.gz"
        path = self.dist / f"tokenfold-{target}" / filename
        with tarfile.open(path, "w:gz") as archive:
            for name, contents in members:
                entry = tarfile.TarInfo(name)
                entry.mode = mode
                entry.size = len(contents)
                archive.addfile(entry, io.BytesIO(contents))
        self.write_checksum(path)
        self.expected.add(filename)

    def write_bundle(self, *, version=VERSION, bad_checksum=False, inaccurate_licenses=False,
                     duplicate_index_field=False):
        bundle = self.dist / "sbom/tokenfold-sboms.tar.gz"
        inventories = []
        with tarfile.open(bundle, "w:gz") as archive:
            def add(name, data):
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))

            for target, _ in TARGETS:
                for binary in ("tokenfold", "tokenfold-proxy"):
                    file = f"{binary}-{target}.cdx.json"
                    data = json.dumps({
                        "bomFormat": "CycloneDX",
                        "metadata": {
                            "component": {"name": binary, "version": VERSION, "type": "application"},
                            "properties": [{"name": "cdx:rustc:sbom:target:triple", "value": target}],
                        },
                        "components": [
                            {"name": "tokenfold-core", "version": VERSION,
                             "purl": f"pkg:cargo/tokenfold-core@{VERSION}?download_url=file://../tokenfold-core"},
                            {"name": "fixture-dep", "version": "1.2.3", "purl": "pkg:cargo/fixture-dep@1.2.3",
                             "licenses": [{"expression": "MIT OR Apache-2.0"}]},
                        ],
                    }).encode()
                    add(file, data)
                    digest = "0" * 64 if bad_checksum else hashlib.sha256(data).hexdigest()
                    inventories.append({"binary": binary, "target": target, "file": file, "sha256": digest})
            index = json.dumps({
                "version": version, "inventories": inventories,
                "third_party_licenses": [{
                    "name": "fixture-dep", "version": "1.2.3", "purl": "pkg:cargo/fixture-dep@1.2.3",
                    "declared": [{"expression": "MIT" if inaccurate_licenses else "MIT OR Apache-2.0"}],
                    "inventories": sorted(entry["file"] for entry in inventories),
                }],
            })
            if duplicate_index_field:
                index = '{"version": "misleading", ' + index[1:]
            add("index.json", index.encode())

    def asset(self, folder, name, *, checksum=False, public=True):
        path = self.dist / folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        data = f"fixture:{name}".encode()
        path.write_bytes(data)
        if public:
            self.expected.add(name)
        if checksum:
            self.write_checksum(path)

    def run_stage(self):
        return subprocess.run([sys.executable, SCRIPT, VERSION, self.dist, self.out],
                              capture_output=True, text=True, check=False)

    def test_stages_exact_public_inventory(self):
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.expected), 11)
        self.assertEqual({p.name for p in self.out.iterdir()}, self.expected)
        for path in self.out.iterdir():
            if path.name != "SHA256SUMS":
                self.assertEqual(path.read_bytes(), next(self.dist.glob(f"*/{path.name}")).read_bytes())
        sums = (self.out / "SHA256SUMS").read_text().splitlines()
        downloads = sorted(self.expected - {"SHA256SUMS"})
        self.assertEqual(sums, [
            f"{hashlib.sha256((self.out / name).read_bytes()).hexdigest()}  {name}"
            for name in downloads
        ])

    def test_rejects_corruption_in_a_private_gnu_addon(self):
        tarball = next(self.dist.glob("sdk-native-*-gnu/*.tgz"))
        tarball.write_bytes(b"wrong private artifact")
        self.assert_refused("checksum mismatch")

    def test_rejects_corruption_in_a_private_musl_addon(self):
        tarball = next(self.dist.glob("sdk-native-*-musl/*.tgz"))
        tarball.write_bytes(b"wrong private artifact")
        self.assert_refused("checksum mismatch")

    def test_stages_windows_sha256sum_binary_sidecars(self):
        directory = self.dist / "tokenfold-x86_64-pc-windows-msvc"
        for sidecar in directory.glob("*.sha256"):
            digest, filename = sidecar.read_text().split()
            sidecar.write_text(f"{digest} *{filename}\n")
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_rejects_a_missing_appimage_updater(self):
        next(self.dist.glob("*/*.zsync")).unlink()
        self.assert_refused("missing")

    def test_rejects_corrupted_zsync_table_with_unchanged_headers_and_length(self):
        path = next(self.dist.glob("*/*.zsync"))
        original = path.read_bytes()
        path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        self.assert_refused(f"checksum mismatch for {path.name}")

    def test_rejects_update_metadata_for_a_different_appimage(self):
        path = next(self.dist.glob("*/*.zsync"))
        original = path.read_bytes()
        name = path.name.removesuffix(".zsync").encode()
        image = path.with_suffix("")
        variants = (
            (b"Filename: " + name, b"Filename: other.AppImage"),
            (b"URL: " + name, b"URL: ../" + name),
            (b"URL: " + name, b"URL: " + name + b"\nURL:other.AppImage"),
            (b"Length: " + str(image.stat().st_size).encode(), b"Length: 99999"),
            (b"SHA-1: " + hashlib.sha1(image.read_bytes()).hexdigest().encode(), b"SHA-1: " + b"0" * 40),
            (b"\n\n" + b"\x00" * 5, b"\n\n"),
            (b"\n\n" + b"\x00" * 5, b"\n\n\x00"),
            (b"Blocksize: 2048", b"Blocksize: 0"),
            (b"Blocksize: 2048", b"Blocksize: 1000"),
            (b"Hash-Lengths: 1,2,3", b"Hash-Lengths: 1,2,4"),
        )
        for case, (field, replacement) in enumerate(variants):
            with self.subTest(field=field):
                self.out = self.out.with_name(f"release-{case}")
                changed = original.replace(field, replacement)
                self.assertNotEqual(changed, original)
                path.write_bytes(changed)
                self.write_checksum(path)  # Exercise the structural checks independently.
                self.assert_refused("zsync")

    def test_rejects_unexpected_files_duplicates_and_directories(self):
        path = self.dist / "sbom" / "nested"
        path.mkdir()
        self.assert_refused("unexpected")
        path.rmdir()
        for name in ("extra.cdx.json", "tokenfold-x86_64-apple-darwin"):
            path = self.dist / "sbom" / name
            path.write_text("not allowed")
            self.assert_refused("unexpected")
            path.unlink()

    def test_rejects_mismatched_digest_or_sidecar_filename(self):
        sidecar = next(self.dist.glob("sdk-native-*/*.sha256"))
        original = sidecar.read_text()
        sidecar.write_text(original.replace(sidecar.stem, "*wrong.tgz"))
        self.assert_refused("sidecar")
        sidecar.write_text(original)
        sidecar.with_suffix("").write_text("wrong bytes")
        self.assert_refused("checksum")

    def test_rejects_duplicate_sbom_index_keys(self):
        self.write_bundle(duplicate_index_field=True)
        self.assert_refused("duplicate JSON key")

    def test_rejects_corrupt_wrong_version_or_mismatched_sbom_bundle(self):
        (self.dist / "sbom/tokenfold-sboms.tar.gz").write_text("not a gzip archive")
        self.assert_refused("SBOM bundle")
        self.write_bundle(version="0.6.2")
        self.assert_refused("SBOM bundle version")
        self.write_bundle(bad_checksum=True)
        self.assert_refused("SBOM checksum mismatch")

    def test_rejects_a_license_report_that_does_not_match_the_checksums_verified_boms(self):
        self.write_bundle(inaccurate_licenses=True)
        self.assert_refused("license report does not match")

    def test_rejects_checksumming_a_binary_archive_missing_its_proxy(self):
        target = "x86_64-apple-darwin"
        cli = (self.dist / f"tokenfold-{target}" / f"tokenfold-{target}").read_bytes()
        self.write_cli_archive(target, [("tokenfold", cli)])
        self.assert_refused("missing executable")

    def test_rejects_an_archived_cli_that_differs_from_the_standalone_cli(self):
        target = "x86_64-pc-windows-msvc"
        raw_cli = self.dist / f"tokenfold-{target}" / f"tokenfold-{target}.exe"
        self.write_cli_archive(target, [("tokenfold.exe", b"x" * raw_cli.stat().st_size),
                                        ("tokenfold-proxy.exe", PROXY)])
        self.assert_refused("archived CLI does not match")

    def test_rejects_an_archived_proxy_that_differs_from_the_build(self):
        target = "x86_64-apple-darwin"
        cli = (self.dist / f"tokenfold-{target}" / f"tokenfold-{target}").read_bytes()
        self.write_cli_archive(target, [("tokenfold", cli), ("tokenfold-proxy", b"fixture:other")])
        self.assert_refused("archived proxy does not match")

    def test_rejects_a_corrupt_gzip_trailer_even_with_a_matching_outer_checksum(self):
        folder = "tokenfold-x86_64-apple-darwin"
        path = self.dist / folder / f"{folder}.tar.gz"
        data = bytearray(path.read_bytes())
        data[-8] ^= 1  # Alter the gzip CRC, not the tar headers or executable contents.
        path.write_bytes(data)
        digest = hashlib.sha256(data).hexdigest()
        path.with_name(path.name + ".sha256").write_text(f"{digest}  {path.name}\n")
        self.assert_refused("invalid binary archive")

    def test_rejects_checksum_records_split_over_multiple_lines(self):
        sidecar = next(self.dist.glob("sdk-native-*/*.sha256"))
        sidecar.write_text(sidecar.read_text().replace("  ", "\n", 1))
        self.assert_refused("invalid SHA-256 sidecar")

    def test_rejects_duplicate_and_nonexecutable_archive_members(self):
        target = "aarch64-unknown-linux-musl"
        cli = (self.dist / f"tokenfold-{target}" / f"tokenfold-{target}").read_bytes()
        members = [("tokenfold", cli), ("tokenfold-proxy", PROXY)]
        self.write_cli_archive(target, [*members, members[1]])
        self.assert_refused("unexpected archive member")
        self.write_cli_archive(target, members, mode=0o644)
        self.assert_refused("not executable")

    def assert_refused(self, explanation):
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(explanation, result.stderr)
        self.assertFalse(self.out.exists(), "do not stage any output until validation passes")


if __name__ == "__main__":
    unittest.main()
