#!/usr/bin/env bash
# Run only through the isolated systemd-run + unshare invocation in named-client-loopback.
set -euo pipefail
test "$$" = 1
stage=$1
test -x "$stage/tokenfold/tokenfold-proxy"
test "$(readlink /proc/self/ns/net)" != "$2"
test "$(readlink /proc/self/ns/mnt)" != "$3"
test "$(findmnt -n -o PROPAGATION /)" = private
ip link set lo up
python3 -I -c 'import socket; assert socket.if_nameindex() == [(1,"lo")]'
test -z "$(ip -4 route show default)$(ip -6 route show default)"
# Delegate only a child of this transient service, never the runner's own user manager.
cg=$(cut -d: -f3 /proc/self/cgroup)
[[ "$cg" =~ ^/system.slice/run-[a-zA-Z0-9_-]+\.service$ ]]
cd "/sys/fs/cgroup$cg"
mkdir worker
chown nobody:nogroup worker worker/cgroup.procs worker/cgroup.threads worker/cgroup.subtree_control
echo 0 >worker/cgroup.procs
cd /
mount -t tmpfs -o nosuid,nodev,noexec,mode=0755 tmpfs /run
mount -t tmpfs -o nosuid,nodev,mode=1777 tmpfs /tmp
mkdir -p /run/systemd/system /tmp/fixture/{tokenfold,tests/spikes}
cd /tmp/fixture
install -m755 "$stage"/tokenfold/tokenfold{,-proxy} tokenfold/
install -m755 "$stage/claude" .
install -m644 "$stage"/tests/spikes/{claude_stream_loopback,service_restart}.py tests/spikes/
# Private TLS fixture for the unmodified, HTTPS-only service profile.
printf '127.0.0.1 localhost api.anthropic.com\n' >hosts
mount --bind "$PWD/hosts" /etc/hosts
# This port threshold is local to the verified network namespace.
echo 443 >/proc/sys/net/ipv4/ip_unprivileged_port_start
openssl req -new -newkey rsa:2048 -nodes -x509 -days 1 -subj /CN=Loopback \
  -keyout /run/ca.key -out ca.crt 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=api.anthropic.com \
  -keyout localhost.key -out /run/leaf.csr 2>/dev/null
printf 'subjectAltName=DNS:api.anthropic.com\nextendedKeyUsage=serverAuth\n' >/run/leaf.ext
openssl x509 -req -days 1 -in /run/leaf.csr -CA ca.crt -CAkey /run/ca.key \
  -set_serial 1 -extfile /run/leaf.ext -out localhost.crt
chown nobody:nogroup localhost.key
mount --bind "$PWD/ca.crt" /etc/ssl/certs/ca-certificates.crt
mount --bind "$PWD" "$PWD"
mount -o remount,bind,ro,nosuid,nodev "$PWD"
mount --bind "$PWD/tokenfold" /usr/local/bin
install -d -o nobody -g nogroup -m0700 /tmp/home /run/user/65534
exec setpriv --reuid=nobody --regid=nogroup --clear-groups \
  --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs \
  env -i HOME=/tmp/home PATH=/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/65534 \
  SYSTEMD_UNIT_PATH=/tmp/home/.config/systemd/user XDG_CONFIG_HOME=/tmp/home/.config \
  TOKENFOLD_CONFIG_DIR=/tmp/home/.config/tokenfold TOKENFOLD_DATA_DIR=/tmp/home/data bash -euo pipefail <<'TEST'
{
  cd /tmp/home
  # A user manager can derive XDG paths from the runner account instead of our
  # private HOME. Compression policy lookup must stay inside this namespace.
  mkdir -p .config/systemd/user "$TOKENFOLD_CONFIG_DIR" data
  printf '[Unit]\nDescription=Temporary Test\nDefaultDependencies=no\n' > .config/systemd/user/default.target
  cp .config/systemd/user/{default,basic}.target
  /usr/lib/systemd/systemd --user --log-target=console --log-level=warning &
  for _ in {1..100}; do
    test -S "$XDG_RUNTIME_DIR/systemd/private" && break
    sleep .05
  done
  systemctl --user is-active default.target
  systemctl --user set-environment "TOKENFOLD_CONFIG_DIR=$TOKENFOLD_CONFIG_DIR" "TOKENFOLD_DATA_DIR=$TOKENFOLD_DATA_DIR"
  systemctl --user show-environment | grep -Fx "TOKENFOLD_CONFIG_DIR=$TOKENFOLD_CONFIG_DIR" >/dev/null
  cli=/usr/local/bin/tokenfold
  printf '[proxy]\nupstream="https://api.anthropic.com"\n[analytics]\nenabled=false\n' > "$HOME/.config/tokenfold/tokenfold.toml"
  paths=(--proxy "$cli-proxy" --config "$HOME/.config/tokenfold/tokenfold.toml")
  pid() { systemctl --user show tokenfold.service -p MainPID --value; }
  ready() {
    for _ in {1..100}; do
      if curl -fsS --max-time 1 http://127.0.0.1:8787/health 2>/dev/null | grep -q '"service_profile":"claude"'; then return; fi
      sleep .05
    done
    return 1
  }
  # Keep the literal shipped hook commands under test without evaluating JSON as shell.
  copilot_hook() {
    /usr/local/bin/tokenfold service ensure --quiet --installed-only --proxy /usr/local/bin/tokenfold-proxy --config "$HOME/.config/tokenfold/tokenfold.toml" </dev/null
  }
  claude_hook() {
    /usr/local/bin/tokenfold service ensure --quiet --installed-only --profile claude --proxy /usr/local/bin/tokenfold-proxy --config "$HOME/.config/tokenfold/tokenfold.toml" </dev/null
  }
  check_hook() {
    "$cli" service stop
    test "$(pid)" = 0
    "$1" >hook.out
    test ! -s hook.out
    local started
    started=$(pid)
    test "$started" -gt 0
    "$1" >hook.out
    test ! -s hook.out
    test "$(pid)" = "$started"
    echo "PASS: $1 started and reused installed service"
  }
  for hook in copilot_hook claude_hook; do
    if "$hook" >hook.out 2>&1; then exit 1; fi
    grep -Fq 'service ensure requires an installed, enabled unit' hook.out
    test ! -e .config/systemd/user/tokenfold.service
  done
  "$cli" service install "${paths[@]}"
  python3 -I /tmp/fixture/tests/spikes/service_restart.py "$cli"
  test "$(pid)" -gt 0
  check_hook copilot_hook
  for _ in {1..100}; do
    if curl -fsS --max-time 1 http://127.0.0.1:8787/health >/dev/null 2>&1; then break; fi
    sleep .05
  done
  curl -fsS --max-time 1 http://127.0.0.1:8787/health >/dev/null
  "$cli" service stop
  "$cli" service uninstall
  paths+=(--profile claude)
  "$cli" service ensure "${paths[@]}"
  ready
  check_hook claude_hook
  ready
  initial=$(pid)
  test "$initial" -gt 0
  "$cli" service ensure "${paths[@]}"
  test "$(pid)" = "$initial"
  "$cli" service status --json
  millis() { python3 -I -c 'import time; print(time.monotonic_ns() // 1000000)'; }
  start=$(millis)
  "$cli" service restart
  ready
  elapsed=$(( $(millis) - start ))
  echo "restart to profile health: $elapsed ms"
  test "$elapsed" -lt 10000
  active=$(pid)
  test "$active" -gt 0
  test "$active" != "$initial"
  start=$(millis)
  systemctl --user kill --signal=KILL tokenfold.service
  for _ in {1..150}; do
    replacement=$(pid)
    if test "$replacement" -gt 0 && test "$replacement" != "$active"; then break; fi
    sleep .05
  done
  test "$replacement" -gt 0
  test "$replacement" != "$active"
  ready
  elapsed=$(( $(millis) - start ))
  echo "automatic recovery to profile health: $elapsed ms"
  test "$elapsed" -lt 10000
  active=$replacement
  python3 -B /tmp/fixture/tests/spikes/claude_stream_loopback.py \
    --claude /tmp/fixture/claude --tokenfold "$cli" --seconds 1 --service-profile
  test "$(pid)" = "$active"
  "$cli" service stop
  test "$(pid)" = 0
  "$cli" service uninstall
  test ! -e .config/systemd/user/tokenfold.service
  test ! -L .config/systemd/user/default.target.wants/tokenfold.service
  test -d data/services/claude
  test ! -L .config/systemd/user/tokenfold.service
  echo "PASS: systemd lifecycle and named Claude warm join"
} </dev/null
TEST
