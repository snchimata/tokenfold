<div align="center">

# Contributing

[Branch model](#branch-model) · [Making a change](#making-a-change) · [Cutting a release](#cutting-a-release) · [Repository rulesets](#repository-rulesets) · [Required status checks](#required-status-checks)

</div>

---

> [!IMPORTANT]
> Participation in this project is governed by the
> [Code of Conduct](CODE_OF_CONDUCT.md).

## Branch model

`main` is the only long-lived branch. It is protected: no direct pushes, no
force-pushes, no deletion. Every change lands through a pull request with green
CI. Releases are annotated `vX.Y.Z` tags on `main` — the tag, not a branch, is
what selects a version for crates.io, PyPI, npm, and GitHub Releases.

There is no `develop`, `preprod`, or `production` branch. Those model a
continuously-deployed service where a branch's HEAD *is* an environment.
Tokenfold publishes versioned artifacts to package registries, so the release
selector is the tag and an extra long-lived branch would gate nothing.

```text
main  ─────●─────●─────●─────●─────  protected, always releasable
           ↑     ↑           ↑
        feat/  fix/       tag v0.4.1 → release.yml → publish-packages.yml
```

Work branches are short-lived and named `feat/…`, `fix/…`, `chore/…`,
`docs/…`, or `release/…`. Delete them after merge.

## Making a change

```sh
git switch main && git pull
git switch -c feat/short-description
# ... commit ...
git push -u origin feat/short-description
gh pr create --fill
gh pr merge --squash --delete-branch    # once CI is green
```

Run the checks in [AGENTS.md](AGENTS.md) before opening the PR; CI runs the
same ones.

For a Linux development environment, open the repository in a Dev Containers
client. [The container](.devcontainer/devcontainer.json) runs as a non-root
user and checks Rust, Node, Python and maturin on creation. Its first build
requires network access. Install Python test dependencies in the active
virtual environment with `python -m pip install -r python-tests/requirements-sdk.txt`.
When changing toolchains, refresh the image digests and run
`python3 .devcontainer/check.py --pins-only` (Python 3.11+).

For the 0.7 large-JSON (C10) check, run
`python benchmarks/run --seed 42 --profile c10` on an otherwise idle machine.
It uses one build job and writes the exact 2 MB fixture's digests, raw warm
latency samples, and live allocations to stdout. It fails if compact output or
exact token accounting changes, p95 exceeds 300 ms, or peak live allocation
(including the input) exceeds 10× input size. This is distinct from the default
seeded smoke and the legacy performance regression check. Run the same profile
on the designated CI runner before recording release qualification.

For deterministic prose selection (C24), run
`cargo bench --locked -j 1 -p tokenfold-core --bench compression_bench -- --c24`.
The profile uses fixed 10,000-character English and CJK inputs. It verifies the
planted answer and retained edges at a 30% visible byte budget, then reports p95
for selection and selection plus one pinned exact count of the concatenated
kept text. The limits are under 1 ms and 2 ms, respectively. This checks the
planner and its count pass, not the full provider request or held-out QA.

To test the packed Node SDK against the official OpenAI client without live
calls, set `TOKENFOLD_TEST_OPENAI_TARBALL` to the absolute path of the pinned
[OpenAI 7.74.0 npm archive](https://registry.npmjs.org/openai/-/openai-7.74.0.tgz),
then run the usual `npm test` from `packages/tokenfold` with the native artifacts
already built. The optional test checks archive integrity before installing it
offline and supplies a fake transport. No API key is needed. The default suite
does not need or fetch this archive.

For the official Anthropic client, set `TOKENFOLD_TEST_ANTHROPIC=1` after
the archives pinned by the [test-only lockfile](packages/tokenfold/test/fixtures/official-anthropic/package-lock.json)
are present in the local npm cache. The packed test uses those exact cached
versions with injected transport. It refuses a missing archive instead of
accessing a registry.

For Vercel AI SDK Gateway, cache the [Gateway fixture](packages/tokenfold/test/fixtures/official-gateway/package-lock.json)
with the same procedure and set `TOKENFOLD_TEST_GATEWAY=1`. Generation and streaming
use injected responses, not a live provider.

## Cutting a release

Release commits go through a PR like everything else.

Align all active Cargo versions/path pins/lockfile, npm root/CLI/native platform
packages and lockfile, the root MCP descriptor and its referenced npm package
version, maintained runtime version, and exact Python select extra.
`python scripts/check-release-versions.py` checks this active set dynamically.
Historical archives/model snapshots are not version-synchronized release packages.
The optional lightweight `tokenfold-select-runtime` wheel/sdist is published with
`tokenfold`; model weights remain a separate explicitly approved acquisition.
For prereleases, Cargo and npm use SemVer (e.g. `0.7.0-alpha.1`); use its
normalized Python version (e.g. `0.7.0a1`) in the runtime manifest and
`__version__`, and pin the Python `select` extra to that exact runtime. For
stable versions, keep the existing same-minor range.

Before release, require the five-platform installed-artifact matrix (Python 3.11/3.13,
Node 22/24), wheel/sdist and packed addon execution, shared fixtures and lifecycle
checks. GNU native addons and musl CLI binaries are distinct assets. A local Windows
pass is not evidence for other targets. See [SDK migration](docs/sdk-migration.md).
Alpha 1 Rust tests also run on Linux, Windows, and both macOS architectures in
the existing workspace, Windows smoke, and cross-platform golden CI jobs.

Release publication validates the private build inputs and stages 11 public
uploads: five paired CLI/proxy archives, two AppImages, two AppImage `.zsync`
files, one SBOM bundle, and one `SHA256SUMS`. The publisher attests those exact 11 files before upload. GitHub adds two source
archives outside that attestation.
The raw CLI binaries and individual checksum sidecars are used for validation
but are not uploaded. `tokenfold-sboms.tar.gz` contains indexed CLI and proxy
CycloneDX inventories for all five release targets; it does not describe the
AppImages or SDKs.
Each paired archive must contain the CLI and proxy executables, and both must
match their internal build references byte for byte.
Each AppImage build checks its embedded updater selector and records a private
SHA-256 checksum for its `.zsync` file. Staging verifies that checksum and checks
that update metadata points to the same release asset, with the right size, image
digest, and block-table length. Verify actual download URLs on the tagged release
separately.
Use a manual **Release** workflow run to build and verify that inventory without
creating a release or publishing packages. It skips the advisory release
benchmark and keeps the npm addon artifacts for one day. This rehearsal does not
replace tagged-candidate or registry qualification.

Alpha, beta, and RC tags create GitHub prereleases. Their AppImages use the
exact release tag instead of `latest`; download newer candidates explicitly.
When registry publication is approved, npm candidates go to `next` without
moving `latest`. Use the exact version for installs and qualification.

```sh
VERSION=0.7.0  # example; substitute the version being released
git switch main && git pull
git switch -c "release/v$VERSION"
# bump: Cargo.toml [workspace.package], inter-crate dep pins, cargo update -w,
#       packages/tokenfold/package.json + optionalDependencies, all native npm manifests,
#       both versions in server.json, Python Select runtime and its extra, CHANGELOG.md
# Platform packages for this version aren't published yet. Keep their lock entries
# as unresolved placeholders instead of asking npm to resolve them from the registry.
python scripts/check-release-versions.py --sync-npm-lock
git push -u origin "release/v$VERSION"
gh pr create --fill && gh pr merge --squash --delete-branch

git switch main && git pull
git tag -a "v$VERSION" -m "v$VERSION" && git push origin "v$VERSION"   # fires release.yml
# Wait for the GitHub Release and the successful Release run. Copy the npm
# addon handoff receipt (RUN_ID followed by seven artifact IDs) from that run's summary.
# Staging also verifies each addon's embedded version, platform and libc.
read -r NATIVE_ARTIFACTS
gh workflow run publish-packages.yml --ref "v$VERSION" -f version="$VERSION" \
  -f native_artifacts="$NATIVE_ARTIFACTS"  # qualification only by default
# After qualification passes and publication is approved, dispatch the same
# command with the original receipt and add -f qualification_only=false.
# The publish run installs the exact proxy crate from crates.io into a fresh
# directory and checks its version. Qualification alone cannot run that check.

# After the workflow succeeds, verify the Cargo registry chain.
for crate in tokenfold-core tokenfold-adapters tokenfold-rag tokenfold-output tokenfold-learn tokenfold-cli tokenfold-proxy; do
  path="${crate:0:2}/${crate:2:2}/$crate"
  curl -sS "https://index.crates.io/$path" | jq -e --arg v "$VERSION" 'select(.vers == $v)' >/dev/null
done
# For candidates, set PYPI_VERSION to the version in the built wheel metadata.
curl -sS https://pypi.org/pypi/tokenfold/json | jq -e --arg v "${PYPI_VERSION:-$VERSION}" '.releases[$v] | length > 0' >/dev/null
npm_tag=latest
case "${VERSION%%+*}" in *-*) npm_tag=next ;; esac
mapfile -t npm_packages < <(node -p 'const p = require("./packages/tokenfold/package.json"); [p.name, ...Object.keys(p.optionalDependencies)].join("\n")')
for package in "${npm_packages[@]}"; do
  encoded=${package/\//%2f}
  test "$(curl -sS "https://registry.npmjs.org/$encoded" | jq -r --arg tag "$npm_tag" '.["dist-tags"][$tag]')" = "$VERSION"
done
```

Use the sparse crates.io index above rather than its JSON API: the JSON API
requires a policy-compliant `User-Agent` and may return HTTP 200 with an error
body to a bare `curl`, which can look like a missing release.

Release tags are protected against deletion and force-moves: a published tag is
immutable, because `publish-packages.yml` builds registry artifacts from the
release it produced.

The Release workflow serializes automated publishers for the same tag. Before
attesting or uploading, it refuses if that tag already has a GitHub Release,
including a draft or partial release, or if absence cannot be verified. Do not
publish the same tag outside the workflow while it runs. A failed partial
release needs manual investigation and recovery using the original verified
artifacts; do not rerun to replace assets, delete the tag, or move it.

Before the first 0.7 publication, configure a [PyPI trusted publisher](https://docs.pypi.org/trusted-publishers/using-a-publisher/)
on **both** `tokenfold` and `tokenfold-select-runtime` for repository
`snchimata/tokenfold`, workflow `publish-packages.yml`, environment `pypi`.
Restrict that GitHub environment to protected release tags. Qualification
validates seven native wheels, one runtime wheel and both source distributions;
it neither requests PyPI credentials nor proves the trust relationship.
Only the publish job requests PyPI identity and generates package attestations.
It uses the staged artifact ID without a checkout or API token. If a file
already exists, stop and reconcile its digest and provenance before recovery;
do not silently skip or overwrite existing distributions.

The npm addon tarballs are copied unchanged from the pinned Release run; keep
its receipt for retries. The Release workflow retains these Actions artifacts
for 30 days. An expired or missing artifact is an error, not a reason to rebuild
or switch to a different set of addons under the same version. Retry the
package workflow with the original receipt; don't rerun the completed Release
producer to retry a registry job.

### One-time npm native 0.6.0 bootstrap

Trusted publishers are per package; the root `tokenfold` configuration does not
authorize creation of `@tokenfold/native-*`. Keep the stricter 2FA policy. The
manual `bootstrap-npm-native.yml` workflow checks the five original native tarballs
from publication run `42955400102` against pinned SHA-256 hashes, then repairs only
their missing repository metadata required for provenance. It verifies unchanged
compiled addon/license bytes and records new tarball hashes in the
`native-bootstrap-tarballs` artifact before staging with provenance. It creates
package placeholders, not a public 0.6.0 SDK. No binaries are rebuilt, package scripts
executed, original assets overwritten, tags moved or 2FA bypassed.

Approve the staged native packages on npm with maintainer 2FA, then configure each
package's GitHub trusted publisher as `snchimata/tokenfold`, workflow
`publish-packages.yml`, with publishing allowed. Do not approve a different tarball.
If a rerun stops at an already-staged version, approve that pending stage before
rerunning; never overwrite it. Once all five native versions are public, rerun only
the failed npm publication job in the original run, then verify all public versions,
artifact digests and a fresh install. Existing tested artifacts remain the source.

Normal releases use the trusted publisher for each native npm package without
falling back to the release token. npm smoke tests and publication use the
exact checksum-verified native tarballs from the pinned Release workflow run.
If native publication fails, verify that the package's trusted publisher
authorizes this repository and workflow before rerunning the failed job.
Don't disable 2FA or change the tag.

## Repository rulesets

The protection above is stored as code in [.github/rulesets/](.github/rulesets/)
so it can be reviewed and re-applied. GitHub has no mechanism to sync these
automatically — apply them once, and re-apply after editing:

```sh
gh api --method POST repos/snchimata/tokenfold/rulesets \
  --input .github/rulesets/main-protection.json
gh api --method POST repos/snchimata/tokenfold/rulesets \
  --input .github/rulesets/release-tags.json

gh api repos/snchimata/tokenfold/rulesets --jq '.[] | "\(.id)\t\(.name)\t\(.enforcement)"'
# to update an existing one: --method PUT .../rulesets/<id>
```

Note: repository admins do **not** automatically bypass rulesets the way they
could opt out of classic branch protection. If you need an escape hatch, add a
`bypass_actors` entry to `main-protection.json` rather than deleting the rule.

## Required status checks

`main-protection.json` requires: `lint`, `test`, `security`, `eval-harness`,
`node-api (Node 22)`, `node-api (Node 24)`, `coverage`, and the three
`golden-cross-platform` matrix legs.

`security` used to be advisory on PR (its old `continue-on-error` condition),
but that gap is closed: the job is now blocking on pull requests as well, so it
is listed above as a required check.

These ordinary CI jobs are deliberately **not** required, because they cannot gate a PR:

| Job | Why it is not required |
|---|---|
| `bench-smoke` | `if: github.event_name == 'push'` — never runs on a PR, so requiring it would block every PR forever |
| `fidelity-smoke` | `continue-on-error` on PRs — always reports success there |

`fidelity-smoke` follows the "advisory on PR, blocking on push to `main`"
policy in [ci.yml](.github/workflows/ci.yml). Now that everything reaches `main`
through a merge, its blocking tier fires *after* the merge rather than
preventing it.

**Review policy:** `main-protection.json` sets `required_approving_review_count`
to `0`. This is a deliberate choice, not an oversight: this is a
single-maintainer project, so an automatic approving review would block every PR
(a second reviewer is not available). The merge gate is instead the required
status checks above plus a deliberate maintainer review of the PR. Do not raise
the approval count expecting an automatic second reviewer — there is no one to
fill that role. If a real second reviewer becomes available, raise the count in
`main-protection.json` and re-apply the ruleset.

### Opt-in raw transport qualification

On a pull request from a branch in this repository, add the
`raw-transport-qualification` label before the next CI-triggering push or
reopen. Applying or removing the label by itself does not start a workflow.
The optional matrix does not run on unlabeled PRs, forks, or main pushes, and
is not a required status check.

Each Windows, Apple Silicon macOS, and Intel macOS runner requires exact
passes for the transport and SDK cases in `scripts/qualify-transport.py`.
These include ordinary and half-close refusals, saturated queues, upstream
timeouts, and launcher pipe closure during active and queued work. On Unix,
the harness also checks SIGINT and SIGTERM directly. Both graceful drain and
forced exit at the configured deadline must pass. A failed runner does not
cancel the others. Normal framed-client tests do not replace the raw probes.

The same label also starts an independent Windows release job. It builds the
integration harness first, then the default CLI/proxy distribution pair, and
runs the harness directly so Cargo cannot replace the optimized proxy with a
test-feature build. Check the checkout tree, binary hashes and every
first-attempt transport result.
A missing test fails the job. This is not an installed-package check.

The label also enables the main-branch route measurements in the Linux
binary job. Check the logged commit, tree and proxy digest, then all 16
route/size rows. Each row reports 21 paired direct and proxy requests.
The 1 KB and 100 KB bodies must compress; 1 MB and 10 MB bodies must pass
through unchanged. Timing is diagnostic, not a provider latency guarantee.
Peak RSS is cumulative for the proxy process, not isolated per request.

### Opt-in Core latency diagnostics

On a pull request from a branch in this repository, add the
`core-latency-diagnostics` label before the next CI-triggering push or reopen.
The label alone does not start a workflow. This optional, non-required job
reuses one optimized Core benchmark build on a shared Ubuntu runner:

- **C7 deadline:** Three warm measurements per layout (12 total), with a
  25 ms deadline and 27.5 ms diagnostic ceiling. Misses are listed in the job
  summary and warned about; correctness failures and incomplete probe reports
  still fail the job.
- **C10 exact JSON:** Twenty-one warm measurements on the fixed 2 MB fixture; the allocation limit measures peak live bytes including input, not RSS.
- **C13 reversible preview:** Nine warm measurements of the 1,000-row
  no-store-write preview. The reported sample p95 is the maximum of those nine
  observations; a value at or above 20 ms fails this optional job.

- **C13 durable publication:** Five warm measurements on fresh filesystem stores,
  each followed by the same request against the populated store. The original
  timing fields cover fresh stores only; `republish_samples_ms` and
  `republish_p95_ms` cover repeated writes. Both must produce identical bytes.
  Time ends when compression and publication return; the probe then reopens the store,
  retrieves every emitted marker and verifies the original bytes outside the timed region.
  Its latency is advisory, with no new threshold. For a local run use
  `cargo bench --locked -p tokenfold-core --bench compression_bench -- --c13-durable 9`.

These sparse shared-runner measurements do not qualify population p95, cold or
SDK/transport latency, restore latency, or GA. A temporary-store publication
sample does not establish performance on production storage.


## Evaluation and human review

The required `eval-harness` job runs the current CLI contract, deterministic
structural-evidence gate, audit-validator tests and human-audit check. It stays
red until a real reviewer resolves stale fixture sign-off; do not bypass it by
refreshing hashes or inventing reviewer metadata. Audit metadata requires a named
reviewer, UTC ISO-8601 timestamp, full reviewed commit and exact generator command.
The check validates provenance syntax and current fixture bytes, not identity or
truth of the human attestation. In addition to parsing, the recorded reviewed
commit must be a 40-hex hash that resolves in the repository (`git cat-file`),
the timestamp must be a valid past UTC ISO-8601 instant, and the reviewer name
must not be a placeholder such as `Developer`. Generate a separate pending file
with `python eval/audit_quality_sample.py --output pending-audit.md`; overwriting an
existing audit requires explicit `--force`. Only `--check` belongs in CI.

Local ruleset changes are not deployed automatically. After the workflow is on a
PR and producing the exact job names, a maintainer must apply the ruleset using
the commands above and confirm with
`gh api repos/snchimata/tokenfold/rules/branches/main` that `security` and
`eval-harness` are required. Do not require a job name that the PR does not emit.

## Maintenance cadence and intentional limitations

The maintainer reviews dependency advisories and available updates monthly and
before each release; security advisories are triaged when reported. Update the
smallest affected set, review lockfile/license changes, and run the relevant CI
checks. Grouped update automation is deferred until it reduces maintenance work.

`ponytail:` is this repository's intentional-limitation marker. Search with
`git grep -n 'ponytail:'`; each marker should state the limit and the condition
for revisiting it. New actionable defects use `TODO:` rather than disguising
unfinished safety work as a deliberate simplification.
