#!/usr/bin/env bash
# End-to-end tests for scripts/install.sh against a local HTTP release server and real packages built by
# scripts/package-desktop.sh. Runs natively on macOS and Linux without touching /Applications or real $HOME.

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH="$ROOT/scripts/install.sh"
PACKAGE_SH="$ROOT/scripts/package-desktop.sh"
HOST_OS=$(uname -s)

WORK=$(mktemp -d)
SERVER_PID=""
BG_PIDS=()

cleanup() {
  local pid
  for pid in "${BG_PIDS[@]+"${BG_PIDS[@]}"}"; do
    kill -KILL "$pid" 2> /dev/null || true
    wait "$pid" 2> /dev/null || true
  done
  if [ -n "$SERVER_PID" ]; then
    kill "$SERVER_PID" 2> /dev/null || true
    wait "$SERVER_PID" 2> /dev/null || true
  fi
  # Ensure chmod 555 test directories can be deleted.
  chmod -R u+w "$WORK" 2> /dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

PASS=0
FAIL=0

pass() {
  PASS=$((PASS + 1))
  printf 'PASS: %s\n' "$1"
}

fail_test() {
  FAIL=$((FAIL + 1))
  printf 'FAIL: %s\n' "$1" >&2
}

assert_eq() {
  local expected=$1 actual=$2 msg=$3
  if [ "$expected" != "$actual" ]; then
    printf '  expected: %s\n  actual:   %s\n' "$expected" "$actual" >&2
    fail_test "$msg"
    return 1
  fi
}

assert_contains() {
  local haystack=$1 needle=$2 msg=$3
  case "$haystack" in
    *"$needle"*) return 0 ;;
    *)
      printf '  expected output to contain: %s\n  actual output:\n%s\n' "$needle" "$haystack" >&2
      fail_test "$msg"
      return 1
      ;;
  esac
}

assert_not_contains() {
  local haystack=$1 needle=$2 msg=$3
  case "$haystack" in
    *"$needle"*)
      printf '  expected output NOT to contain: %s\n  actual output:\n%s\n' "$needle" "$haystack" >&2
      fail_test "$msg"
      return 1
      ;;
    *) return 0 ;;
  esac
}

write_sha256() {
  local file=$1
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$file" > "$file.sha256"
  else
    shasum -a 256 "$file" > "$file.sha256"
  fi
}

make_fake_shaman() {
  local dest=$1 version=$2
  cat > "$dest" <<EOF
#!/usr/bin/env bash
case "\${1:-}" in
  --version)
    printf 'shaman %s\n' '$version'
    ;;
  server)
    case "\${2:-}" in
      status)
        if [ -n "\${SHAMAN_TEST_SERVER_FILE:-}" ] && [ -f "\$SHAMAN_TEST_SERVER_FILE" ]; then
          exit 0
        fi
        exit 1
        ;;
      stop)
        if [ -n "\${SHAMAN_TEST_EVENT_LOG:-}" ]; then
          if [ -n "\${SHAMAN_TEST_APP_PID:-}" ] && kill -0 "\$SHAMAN_TEST_APP_PID" 2> /dev/null; then
            printf 'server-stop:app-still-running\n' >> "\$SHAMAN_TEST_EVENT_LOG"
          else
            printf 'server-stop:app-already-gone\n' >> "\$SHAMAN_TEST_EVENT_LOG"
          fi
        fi
        if [ -n "\${SHAMAN_TEST_SERVER_FILE:-}" ]; then
          rm -f "\$SHAMAN_TEST_SERVER_FILE"
        fi
        exit 0
        ;;
    esac
    ;;
esac
EOF
  chmod 755 "$dest"
}

make_fake_app() {
  local dest=$1 version=$2
  cat > "$dest" <<EOF
#!/usr/bin/env bash
printf 'shaman-desktop %s\n' '$version'
EOF
  chmod 755 "$dest"
}

build_bare_archive() {
  local tag=$1 target=$2 shaman_bin=$3 out_dir=$4
  local stage stem file
  stem="shaman-$tag-$target"
  file="$stem.tar.gz"
  stage="$WORK/bare-stage-$tag-$target"
  rm -rf "$stage"
  mkdir -p "$stage/$stem"
  cp -p "$shaman_bin" "$stage/$stem/shaman"
  mkdir -p "$out_dir"
  (cd "$stage" && tar -czf "$out_dir/$file" "$stem")
  (cd "$out_dir" && write_sha256 "$file")
}

detect_host_target() {
  local arch
  arch=$(uname -m)
  case "$HOST_OS" in
    Darwin)
      printf 'aarch64-apple-darwin\n'
      ;;
    Linux)
      case "$arch" in
        x86_64 | amd64) printf 'x86_64-unknown-linux-gnu\n' ;;
        aarch64 | arm64) printf 'aarch64-unknown-linux-gnu\n' ;;
        *) printf 'unsupported Linux arch: %s\n' "$arch" >&2; exit 1 ;;
      esac
      ;;
    *)
      printf 'unsupported host OS: %s\n' "$HOST_OS" >&2
      exit 1
      ;;
  esac
}

HOST_TARGET=$(detect_host_target)
LINUX_TARGET="x86_64-unknown-linux-gnu"
if [ "$HOST_OS" = Linux ]; then
  LINUX_TARGET=$HOST_TARGET
fi

# Build release fixtures for v0.1.0 (bare + desktop), v0.2.0 (bare + desktop), v0.3.0 (bare ONLY).
FIXTURES="$WORK/releases"
mkdir -p "$FIXTURES/v0.1.0" "$FIXTURES/v0.2.0" "$FIXTURES/v0.3.0"

for ver in 0.1.0 0.2.0 0.3.0; do
  tag="v$ver"
  bin_dir="$WORK/bins/$tag"
  mkdir -p "$bin_dir"
  make_fake_shaman "$bin_dir/shaman" "$ver"
  make_fake_app "$bin_dir/shaman-desktop" "$ver"

  build_bare_archive "$tag" "x86_64-unknown-linux-gnu" "$bin_dir/shaman" "$FIXTURES/$tag"
  build_bare_archive "$tag" "aarch64-unknown-linux-gnu" "$bin_dir/shaman" "$FIXTURES/$tag"
  if [ "$HOST_OS" = Darwin ]; then
    build_bare_archive "$tag" "$HOST_TARGET" "$bin_dir/shaman" "$FIXTURES/$tag"
  fi

  if [ "$ver" != "0.3.0" ]; then
    bash "$PACKAGE_SH" \
      --target "$LINUX_TARGET" \
      --tag "$tag" \
      --app "$bin_dir/shaman-desktop" \
      --shaman "$bin_dir/shaman" \
      --out "$FIXTURES/$tag" > /dev/null
    if [ "$HOST_OS" = Darwin ]; then
      bash "$PACKAGE_SH" \
        --target "$HOST_TARGET" \
        --tag "$tag" \
        --app "$bin_dir/shaman-desktop" \
        --shaman "$bin_dir/shaman" \
        --out "$FIXTURES/$tag" > /dev/null
      # Remove .dmg fixtures so macOS tests prove install.sh uses the .zip archive exclusively.
      rm -f "$FIXTURES/$tag/shaman-desktop-$tag-$HOST_TARGET.dmg" \
        "$FIXTURES/$tag/shaman-desktop-$tag-$HOST_TARGET.dmg.sha256"
    fi
  fi
done

# Start local HTTP server mimicking GitHub's release redirects and downloads.
PORT_FILE="$WORK/server.port"
python3 - "$FIXTURES" "$PORT_FILE" <<'PY' &
import http.server
import os
import sys

fixtures_dir = sys.argv[1]
port_file = sys.argv[2]
latest_tag = "v0.2.0"

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def _serve(self, send_body):
        path = self.path
        if path == "/releases/latest":
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/releases/tag/{latest_tag}")
            self.end_headers()
            return
        if path.startswith("/releases/tag/"):
            tag = path[len("/releases/tag/"):]
            if os.path.isdir(os.path.join(fixtures_dir, tag)):
                self.send_response(200)
                self.end_headers()
                return
            self.send_response(404)
            self.end_headers()
            return
        if path.startswith("/releases/download/"):
            rel = path[len("/releases/download/"):]
            full = os.path.normpath(os.path.join(fixtures_dir, rel))
            if full.startswith(os.path.normpath(fixtures_dir) + os.sep) and os.path.isfile(full):
                data = open(full, "rb").read()
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                if send_body:
                    self.wfile.write(data)
                return
        self.send_response(404)
        self.end_headers()

    def do_HEAD(self):
        self._serve(False)

    def do_GET(self):
        self._serve(True)

with http.server.HTTPServer(("127.0.0.1", 0), Handler) as httpd:
    with open(port_file, "w") as f:
        f.write(str(httpd.server_address[1]))
    httpd.serve_forever()
PY
SERVER_PID=$!

for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  [ -s "$PORT_FILE" ] && break
  sleep 0.1
done
[ -s "$PORT_FILE" ] || { printf 'error: fixture server failed to start\n' >&2; exit 1; }
PORT=$(cat "$PORT_FILE")
RELEASES_URL="http://127.0.0.1:$PORT/releases"

# Runs install.sh detached from any controlling terminal (no /dev/tty).
run_no_tty() {
  python3 - "$INSTALL_SH" <<'PY'
import os, subprocess, sys
script = sys.argv[1]
env = os.environ.copy()
res = subprocess.run(
    ["bash", script],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
    start_new_session=True,
    env=env,
)
sys.stdout.buffer.write(res.stdout)
sys.exit(res.returncode)
PY
}

# Runs install.sh under a real PTY (real /dev/tty), sending one line per "[y/N] " prompt.
# Arguments: reply1 reply2 ...
run_with_tty() {
  python3 - "$INSTALL_SH" "$@" <<'PY'
import errno, os, pty, select, sys, time

script = sys.argv[1]
replies = sys.argv[2:]
pid, master_fd = pty.fork()
if pid == 0:
    os.execvp("bash", ["bash", script])

buf = b""
out = bytearray()
reply_idx = 0
prompt_marker = b"[y/N] "
deadline = time.time() + 30.0

while True:
    remaining = deadline - time.time()
    if remaining <= 0:
        os.kill(pid, 9)
        break
    r, _, _ = select.select([master_fd], [], [], min(0.1, remaining))
    if not r:
        # Check if child exited.
        wpid, status = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            break
        continue
    try:
        chunk = os.read(master_fd, 4096)
    except OSError as exc:
        if exc.errno == errno.EIO:
            break
        raise
    if not chunk:
        break
    out.extend(chunk)
    buf += chunk
    while prompt_marker in buf:
        pos = buf.index(prompt_marker) + len(prompt_marker)
        buf = buf[pos:]
        answer = replies[reply_idx] if reply_idx < len(replies) else ""
        reply_idx += 1
        os.write(master_fd, (answer + "\n").encode("utf-8"))

try:
    _, status = os.waitpid(pid, 0)
except ChildProcessError:
    status = 0
os.close(master_fd)
sys.stdout.buffer.write(bytes(out))
if os.WIFEXITED(status):
    sys.exit(os.WEXITSTATUS(status))
sys.exit(1)
PY
}

# Spawns an executable detached (double-forked) so PID 1 reaps it immediately on exit (no zombie).
spawn_detached() {
  python3 - "$@" <<'PY'
import subprocess, sys
p = subprocess.Popen(
    sys.argv[1:],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
    start_new_session=True,
)
print(p.pid)
PY
}

# Helper creating an isolated sandbox directory per test case.
new_case() {
  local name=$1 dir
  dir="$WORK/case-$name"
  rm -rf "$dir"
  mkdir -p "$dir/home" "$dir/bin" "$dir/apps" "$dir/xdg"
  printf '%s\n' "$dir"
}

# Creates a stub bin directory simulating x86_64 glibc Linux when running on macOS.
make_linux_stubs() {
  local stub_dir=$1
  mkdir -p "$stub_dir"
  cat > "$stub_dir/uname" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  -s) printf 'Linux\n' ;;
  -m) printf 'x86_64\n' ;;
  *) printf 'Linux\n' ;;
esac
EOF
  cat > "$stub_dir/ldd" <<'EOF'
#!/usr/bin/env bash
printf 'ldd (Ubuntu GLIBC 2.39) 2.39\n'
EOF
  chmod 755 "$stub_dir/uname" "$stub_dir/ldd"
}

# Creates uname/getconf/ldd stubs for testing Linux arch and libc preflight on any host.
make_linux_preflight_stubs() {
  local stub_dir=$1 arch=$2 getconf_out=$3 ldd_out=$4
  mkdir -p "$stub_dir"
  cat > "$stub_dir/uname" <<EOF
#!/usr/bin/env bash
case "\${1:-}" in
  -s) printf 'Linux\n' ;;
  -m) printf '%s\n' '$arch' ;;
  *) printf 'Linux\n' ;;
esac
EOF
  if [ "$getconf_out" = "__FAIL__" ]; then
    cat > "$stub_dir/getconf" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
  else
    cat > "$stub_dir/getconf" <<EOF
#!/usr/bin/env bash
printf '%s\n' '$getconf_out'
EOF
  fi
  cat > "$stub_dir/ldd" <<EOF
#!/usr/bin/env bash
printf '%b\n' '$ldd_out'
EOF
  chmod 755 "$stub_dir/uname" "$stub_dir/getconf" "$stub_dir/ldd"
}

is_desktop_installed_for_case() {
  local c=$1
  if [ "$HOST_OS" = Darwin ]; then
    [ -d "$c/apps/Shaman.app" ] || [ -d "$c/home/Applications/Shaman.app" ]
  else
    [ -x "$c/bin/shaman-desktop" ]
  fi
}

# ---------------------------------------------------------------------------
# 1. Question & environment variable tests
# ---------------------------------------------------------------------------

# 1a. Non-interactive (no terminal): answer is no, silent.
c=$(new_case no-tty-default)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  run_no_tty
)
assert_not_contains "$out" "Install the desktop app as well?" "no-tty does not prompt"
assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "no-tty installs bare shaman"
if is_desktop_installed_for_case "$c"; then
  fail_test "no-tty must not install desktop app"
else
  pass "non-interactive defaults to no and installs bare shaman only"
fi

# 1b. Non-interactive with SHAMAN_YES=1: still does NOT install desktop app.
c=$(new_case no-tty-yes)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_YES=1 \
  run_no_tty
)
assert_not_contains "$out" "Install the desktop app as well?" "no-tty SHAMAN_YES=1 does not prompt"
assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "no-tty SHAMAN_YES=1 installs bare shaman"
if is_desktop_installed_for_case "$c"; then
  fail_test "SHAMAN_YES=1 with no tty must not install desktop app"
else
  pass "SHAMAN_YES=1 with no terminal does not install desktop app"
fi

# 1c. Interactive with SHAMAN_YES=1: STILL asks desktop question, Enter defaults to no.
c=$(new_case tty-yes-still-asks)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_YES=1 \
  run_with_tty ""
)
assert_contains "$out" "Install the desktop app as well? [y/N]" "SHAMAN_YES=1 still asks desktop question"
if is_desktop_installed_for_case "$c"; then
  fail_test "SHAMAN_YES=1 with Enter reply must default to no"
else
  pass "SHAMAN_YES=1 does not answer desktop question and Enter defaults to no"
fi

# 1d. Interactive reply 'n' installs bare shaman only.
c=$(new_case tty-no)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  run_with_tty "n"
)
assert_contains "$out" "Install the desktop app as well? [y/N]" "tty asks desktop question"
if is_desktop_installed_for_case "$c"; then
  fail_test "tty 'n' must not install desktop app"
else
  pass "interactive 'n' installs bare shaman only"
fi

# 1e. Interactive reply 'y' installs desktop app.
c=$(new_case tty-yes)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  run_with_tty "y"
)
assert_contains "$out" "Install the desktop app as well? [y/N]" "tty asks desktop question before y"
if is_desktop_installed_for_case "$c"; then
  pass "interactive 'y' installs desktop app"
else
  fail_test "interactive 'y' should install desktop app"
fi

# 1f. SHAMAN_DESKTOP=0 silences question on tty and skips desktop app.
c=$(new_case env-desktop-0)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_with_tty "y"
)
assert_not_contains "$out" "Install the desktop app as well?" "SHAMAN_DESKTOP=0 silences question"
if is_desktop_installed_for_case "$c"; then
  fail_test "SHAMAN_DESKTOP=0 must not install desktop app"
else
  pass "SHAMAN_DESKTOP=0 silences question and skips desktop app"
fi

# 1g. SHAMAN_DESKTOP=1 silences question on tty and installs desktop app.
c=$(new_case env-desktop-1)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=1 \
  run_with_tty "n"
)
assert_not_contains "$out" "Install the desktop app as well?" "SHAMAN_DESKTOP=1 silences question"
if is_desktop_installed_for_case "$c"; then
  pass "SHAMAN_DESKTOP=1 silences question and installs desktop app"
else
  fail_test "SHAMAN_DESKTOP=1 should install desktop app"
fi

# 1h. Invalid SHAMAN_DESKTOP fails cleanly.
c=$(new_case env-desktop-invalid)
if out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=maybe \
  run_no_tty
); then
  fail_test "invalid SHAMAN_DESKTOP must fail"
else
  assert_contains "$out" "SHAMAN_DESKTOP must be 0 or 1" "invalid SHAMAN_DESKTOP message"
  pass "invalid SHAMAN_DESKTOP fails cleanly"
fi

# 1i. Bare shaman already at tag still asks desktop question BEFORE already-installed return.
c=$(new_case bare-already-installed-asks)
HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
[ -f "$c/bin/shaman" ] && [ ! -L "$c/bin/shaman" ]
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  run_with_tty "n"
)
assert_contains "$out" "Install the desktop app as well? [y/N]" "re-run at same tag asks before already-installed"
assert_contains "$out" "already installed" "re-run declining desktop returns already installed"

out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  run_with_tty "y"
)
assert_contains "$out" "Install the desktop app as well? [y/N]" "re-run at same tag asks again"
if is_desktop_installed_for_case "$c"; then
  if [ "$HOST_OS" = Darwin ]; then
    [ -L "$c/bin/shaman" ] || fail_test "macOS bare-to-desktop conversion must replace bare file with symlink"
  fi
  pass "re-run at same tag asks before already-installed and installs desktop app on yes"
else
  fail_test "re-run at same tag answering yes should install desktop app"
fi

# 1j. Upgrade tip: printed only when upgrading an existing install with no SHAMAN_VERSION pinned and no desktop addition.
c=$(new_case upgrade-tip-fresh)
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_DESKTOP=0 \
  run_no_tty
)
assert_not_contains "$out" "Tip: next time you can also run 'shaman update'." "fresh install does not print upgrade tip"

c=$(new_case upgrade-tip-bare)
HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_DESKTOP=0 \
  run_no_tty
)
assert_contains "$out" "Tip: next time you can also run 'shaman update'." "unpinned bare upgrade prints upgrade tip"

c=$(new_case upgrade-tip-pinned)
HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.2.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty
)
assert_not_contains "$out" "Tip: next time you can also run 'shaman update'." "pinned SHAMAN_VERSION upgrade does not print upgrade tip"

c=$(new_case upgrade-tip-add-desktop)
HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
out=$(
  HOME="$c/home" \
  PATH="$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  SHAMAN_APPLICATIONS_DIR="$c/apps" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_DESKTOP=1 \
  run_no_tty
)
assert_not_contains "$out" "Tip: next time you can also run 'shaman update'." "adding desktop app does not print upgrade tip"
pass "upgrade tip prints only for unpinned upgrades without desktop addition"

# ---------------------------------------------------------------------------
# 2. macOS-native tests (real ditto .zip extraction, bundle placement, symlink, upgrade, running app)
# ---------------------------------------------------------------------------

if [ "$HOST_OS" = Darwin ]; then
  # 2a. Writable /Applications -> installs there, symlink points into bundle.
  c=$(new_case macos-writable-apps)
  out=$(
    HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty
  )
  assert_not_contains "$out" "hdiutil: WARNING" "macOS desktop install emits no hdiutil deprecation warning"
  assert_not_contains "$out" "is deprecated" "macOS desktop install emits no deprecation warning"
  [ -d "$c/apps/Shaman.app" ] || fail_test "macOS writable /Applications should hold Shaman.app"
  [ ! -d "$c/home/Applications/Shaman.app" ] || fail_test "macOS should not also write ~/Applications"
  [ -L "$c/bin/shaman" ] || fail_test "macOS shaman must be a symlink"
  assert_eq "$c/apps/Shaman.app/Contents/Helpers/shaman" "$(readlink "$c/bin/shaman")" "macOS symlink target"
  assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "macOS symlink runs bundled shaman"
  pass "macOS installs Shaman.app to writable /Applications and symlinks shaman"

  # 2b. Non-writable /Applications -> falls back to ~/Applications.
  c=$(new_case macos-readonly-apps)
  chmod 555 "$c/apps"
  HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty > /dev/null
  [ -d "$c/home/Applications/Shaman.app" ] || fail_test "macOS non-writable /Applications should use ~/Applications"
  [ -L "$c/bin/shaman" ] || fail_test "macOS ~/Applications install must symlink shaman"
  assert_eq "$c/home/Applications/Shaman.app/Contents/Helpers/shaman" "$(readlink "$c/bin/shaman")" "macOS ~/Applications symlink"

  # 2c. Now make /Applications writable again and upgrade -> must upgrade ~/Applications/Shaman.app where it sits!
  chmod 755 "$c/apps"
  out=$(
    HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    run_with_tty "n"
  )
  assert_not_contains "$out" "Install the desktop app as well?" "macOS upgrade asks nothing about desktop app"
  assert_contains "$out" "Tip: next time you can also run 'shaman update'." "macOS unpinned desktop upgrade prints upgrade tip"
  [ ! -d "$c/apps/Shaman.app" ] || fail_test "macOS upgrade must not move ~/Applications/Shaman.app to /Applications"
  assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "macOS in-place upgrade updates bundled shaman"
  assert_eq "shaman-desktop 0.2.0" "$("$c/home/Applications/Shaman.app/Contents/MacOS/shaman-desktop")" "macOS in-place upgrade updates app"
  pass "macOS falls back to ~/Applications when /Applications is read-only and upgrades in place"

  # 2d. Missing desktop asset guard on macOS: v0.3.0 has bare shaman only -> stops and upgrades NOTHING.
  if out=$(
    HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.3.0 \
    run_no_tty
  ); then
    fail_test "macOS missing desktop asset must stop and fail"
  else
    assert_contains "$out" "nothing was upgraded" "macOS missing desktop asset message"
    assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "macOS missing asset keeps v0.2.0 shaman"
    assert_eq "shaman-desktop 0.2.0" "$("$c/home/Applications/Shaman.app/Contents/MacOS/shaman-desktop")" "macOS missing asset keeps v0.2.0 app"
    pass "macOS missing desktop asset stops and upgrades nothing"
  fi

  # 2e. Fresh install asking for SHAMAN_DESKTOP=1 on release without desktop asset fails and installs nothing.
  c=$(new_case macos-fresh-missing-desktop)
  if out=$(
    HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.3.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty
  ); then
    fail_test "macOS SHAMAN_DESKTOP=1 on missing desktop asset must fail"
  else
    assert_contains "$out" "has no desktop app build" "macOS fresh missing desktop asset error message"
    [ ! -e "$c/bin/shaman" ] || fail_test "macOS SHAMAN_DESKTOP=1 on missing asset must not install bare shaman"
    pass "macOS SHAMAN_DESKTOP=1 on missing desktop asset fails and installs nothing"
  fi

  # 2f. Upgrade under a running window + running Server on macOS.
  c=$(new_case macos-running-upgrade)
  HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty > /dev/null

  # Replace the app executable with a real native Mach-O binary (/bin/sleep, ad-hoc signed outside the bundle
  # so codesign treats it as a standalone Mach-O) so `ps -axo pid=,stat=,comm=` sees its exact path.
  cp /bin/sleep "$c/sleep-bin"
  chmod 755 "$c/sleep-bin"
  codesign --force --sign - "$c/sleep-bin" 2> /dev/null
  mv -f "$c/sleep-bin" "$c/apps/Shaman.app/Contents/MacOS/shaman-desktop"
  APP_PID=$(spawn_detached "$c/apps/Shaman.app/Contents/MacOS/shaman-desktop" 60)
  BG_PIDS+=("$APP_PID")
  sleep 0.2
  kill -0 "$APP_PID" 2> /dev/null || { fail_test "fake macOS app failed to start"; exit 1; }

  SERVER_FILE="$c/server.running"
  EVENT_LOG="$c/events.log"
  touch "$SERVER_FILE"

  # Stub osascript to record the quit call and exit the fake app cleanly, proving osascript runs BEFORE server stop.
  mkdir -p "$c/stubs"
  cat > "$c/stubs/osascript" <<EOF
#!/usr/bin/env bash
printf 'osascript-quit:%s\n' "\${!#}" >> "$EVENT_LOG"
kill -TERM "$APP_PID" 2> /dev/null || true
exit 0
EOF
  chmod 755 "$c/stubs/osascript"

  # First: answering 'n' leaves v0.1.0 installed and app/Server still running.
  if out=$(
    HOME="$c/home" \
    PATH="$c/stubs:$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.2.0 \
    SHAMAN_TEST_SERVER_FILE="$SERVER_FILE" \
    SHAMAN_TEST_EVENT_LOG="$EVENT_LOG" \
    SHAMAN_TEST_APP_PID="$APP_PID" \
    run_with_tty "n"
  ); then
    fail_test "macOS declining running upgrade must fail"
  else
    assert_contains "$out" "Shaman is running. Stopping it will interrupt any work in progress. Stop it and continue?" "macOS running question wording"
    assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "macOS declined running upgrade keeps v0.1.0"
    kill -0 "$APP_PID" 2> /dev/null || fail_test "macOS declined upgrade must not kill running app"
    [ -f "$SERVER_FILE" ] || fail_test "macOS declined upgrade must not stop running Server"
  fi

  # Second: answering 'y' quits app via osascript BEFORE stopping Server, upgrades to v0.2.0, says to open Shaman again.
  if ! out=$(
    HOME="$c/home" \
    PATH="$c/stubs:$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.2.0 \
    SHAMAN_TEST_SERVER_FILE="$SERVER_FILE" \
    SHAMAN_TEST_EVENT_LOG="$EVENT_LOG" \
    SHAMAN_TEST_APP_PID="$APP_PID" \
    run_with_tty "y"
  ); then
    printf '  install.sh output:\n%s\n' "$out" >&2
    fail_test "macOS accepting running upgrade should succeed"
  fi
  assert_contains "$out" "Shaman is running." "macOS running prompt shown"
  assert_not_contains "$out" "Install the desktop app as well?" "macOS running upgrade does not ask desktop question"
  assert_contains "$out" "Open Shaman again" "macOS running upgrade tells user to open Shaman again"
  assert_not_contains "$out" "Tip: next time you can also run 'shaman update'." "macOS pinned running upgrade does not print upgrade tip"
  assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "macOS running upgrade updates shaman to v0.2.0"
  assert_eq "shaman-desktop 0.2.0" "$("$c/apps/Shaman.app/Contents/MacOS/shaman-desktop")" "macOS running upgrade updates app to v0.2.0"
  [ ! -f "$SERVER_FILE" ] || fail_test "macOS running upgrade must stop Server"
  if kill -0 "$APP_PID" 2> /dev/null; then
    fail_test "macOS running upgrade must quit running app"
  fi
  events=$(cat "$EVENT_LOG")
  expected_events=$(printf 'osascript-quit:%s\nserver-stop:app-already-gone' "$c/apps/Shaman.app")
  assert_eq "$expected_events" "$events" "macOS quits app via osascript BEFORE stopping Server"
  pass "macOS upgrade under running window + Server quits app first, stops Server, upgrades, and says to open again"

  # 2g. macOS .zip flow uses ditto -x -k --noqtn (never hdiutil/diskutil) and touches Shaman.app.
  c=$(new_case macos-zip-flow)
  mkdir -p "$c/stubs"
  DITTO_LOG="$c/ditto.log"
  TOUCH_LOG="$c/touch.log"
  cat > "$c/stubs/hdiutil" <<'EOF'
#!/usr/bin/env bash
printf 'unexpected hdiutil invocation\n' >&2
exit 1
EOF
  cat > "$c/stubs/diskutil" <<'EOF'
#!/usr/bin/env bash
printf 'unexpected diskutil invocation\n' >&2
exit 1
EOF
  cat > "$c/stubs/ditto" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$DITTO_LOG"
exec /usr/bin/ditto "\$@"
EOF
  cat > "$c/stubs/touch" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$TOUCH_LOG"
exec /usr/bin/touch "\$@"
EOF
  chmod 755 "$c/stubs/hdiutil" "$c/stubs/diskutil" "$c/stubs/ditto" "$c/stubs/touch"
  HOME="$c/home" \
    PATH="$c/stubs:$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    SHAMAN_APPLICATIONS_DIR="$c/apps" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty > /dev/null
  assert_contains "$(cat "$DITTO_LOG")" "-x -k --noqtn" "macOS unpacks .zip with ditto -x -k --noqtn"
  assert_contains "$(cat "$TOUCH_LOG")" "$c/apps/Shaman.app" "macOS touches Shaman.app to refresh Launch Services"
  pass "macOS unpacks .zip with ditto -x -k --noqtn without hdiutil/diskutil and touches Shaman.app"
fi

# ---------------------------------------------------------------------------
# 3. Linux tests (native on Linux, and with uname/ldd stubs on macOS too!)
# ---------------------------------------------------------------------------

LINUX_STUB_PREFIX=""
if [ "$HOST_OS" != Linux ]; then
  make_linux_stubs "$WORK/linux-stubs"
  LINUX_STUB_PREFIX="$WORK/linux-stubs:"
fi

# 3a. Fresh Linux desktop install: both binaries, desktop entry with full Exec path, icons.
c=$(new_case linux-fresh)
HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=1 \
  run_no_tty > /dev/null

assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "Linux installs shaman"
assert_eq "shaman-desktop 0.1.0" "$("$c/bin/shaman-desktop")" "Linux installs shaman-desktop"
desktop_file="$c/xdg/applications/ai.shaman.desktop.desktop"
[ -f "$desktop_file" ] || fail_test "Linux writes ai.shaman.desktop.desktop"
assert_contains "$(cat "$desktop_file")" "Exec=$c/bin/shaman-desktop" "Linux desktop entry has full Exec path"
assert_contains "$(cat "$desktop_file")" "Icon=ai.shaman.desktop" "Linux desktop entry has Icon=ai.shaman.desktop"
cmp -s "$ROOT/assets/icon/app-icon.svg" "$c/xdg/icons/hicolor/scalable/apps/ai.shaman.desktop.svg" \
  || fail_test "Linux scalable SVG icon matches source"
cmp -s "$ROOT/assets/icon/app-icon-48.png" "$c/xdg/icons/hicolor/48x48/apps/ai.shaman.desktop.png" \
  || fail_test "Linux 48x48 PNG icon matches source"
cmp -s "$ROOT/assets/icon/app-icon-256.png" "$c/xdg/icons/hicolor/256x256/apps/ai.shaman.desktop.png" \
  || fail_test "Linux 256x256 PNG icon matches source"
if command -v desktop-file-validate > /dev/null 2>&1; then
  desktop-file-validate "$desktop_file" || fail_test "desktop-file-validate failed on $desktop_file"
fi
pass "Linux installs both binaries, desktop entry with full Exec path, and hicolor icons"

# 3b. Linux install directory with spaces and '$' quotes and escapes Exec properly.
c=$(new_case linux-spaces)
space_bin="$c/my tools/bin"
HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$space_bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$space_bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=1 \
  run_no_tty > /dev/null
space_desktop="$c/xdg/applications/ai.shaman.desktop.desktop"
assert_contains "$(cat "$space_desktop")" "Exec=\"$space_bin/shaman-desktop\"" "Linux Exec quotes path with spaces"
if command -v desktop-file-validate > /dev/null 2>&1; then
  desktop-file-validate "$space_desktop" || fail_test "desktop-file-validate failed on spaced Exec path"
fi

c=$(new_case linux-dollar)
dollar_bin="$c/my \$tools/bin"
HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$dollar_bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$dollar_bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=1 \
  run_no_tty > /dev/null
dollar_desktop="$c/xdg/applications/ai.shaman.desktop.desktop"
assert_contains "$(cat "$dollar_desktop")" "Exec=\"$c/my \\\\\$tools/bin/shaman-desktop\"" "Linux Exec escapes \$ as \\\\\$ inside Desktop Entry string"
if command -v desktop-file-validate > /dev/null 2>&1; then
  desktop-file-validate "$dollar_desktop" || fail_test "desktop-file-validate failed on \$ Exec path"
fi
pass "Linux quotes and escapes Exec paths containing spaces and \$"

# 3c. Linux upgrade from v0.1.0 to v0.2.0 asks nothing, upgrades both binaries; missing asset v0.3.0 stops.
c=$(new_case linux-upgrade)
HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=1 \
  run_no_tty > /dev/null

out=$(
  HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  run_with_tty "n"
)
assert_not_contains "$out" "Install the desktop app as well?" "Linux upgrade asks nothing about desktop app"
assert_contains "$out" "Tip: next time you can also run 'shaman update'." "Linux unpinned desktop upgrade prints upgrade tip"
assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "Linux upgrade updates shaman"
assert_eq "shaman-desktop 0.2.0" "$("$c/bin/shaman-desktop")" "Linux upgrade updates shaman-desktop"

if out=$(
  HOME="$c/home" \
  PATH="${LINUX_STUB_PREFIX}$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.3.0 \
  run_no_tty
); then
  fail_test "Linux missing desktop asset must fail"
else
  assert_contains "$out" "nothing was upgraded" "Linux missing desktop asset message"
  assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "Linux missing asset keeps v0.2.0 shaman"
  assert_eq "shaman-desktop 0.2.0" "$("$c/bin/shaman-desktop")" "Linux missing asset keeps v0.2.0 app"
fi
pass "Linux upgrades desktop install silently and stops on missing desktop asset"

# 3d. Native Linux running window + running Server upgrade (real /proc/<pid>/exe matching).
if [ "$HOST_OS" = Linux ]; then
  c=$(new_case linux-running-upgrade)
  HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    XDG_DATA_HOME="$c/xdg" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=1 \
    run_no_tty > /dev/null

  rm -f "$c/bin/shaman-desktop"
  cp "$(command -v sleep)" "$c/bin/shaman-desktop"
  chmod 755 "$c/bin/shaman-desktop"
  APP_PID=$(spawn_detached "$c/bin/shaman-desktop" 60)
  BG_PIDS+=("$APP_PID")
  sleep 0.2
  kill -0 "$APP_PID" 2> /dev/null || { fail_test "fake Linux app failed to start"; exit 1; }

  SERVER_FILE="$c/server.running"
  EVENT_LOG="$c/events.log"
  touch "$SERVER_FILE"

  out=$(
    HOME="$c/home" \
    PATH="$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="$RELEASES_URL" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    XDG_DATA_HOME="$c/xdg" \
    SHAMAN_VERSION=v0.2.0 \
    SHAMAN_TEST_SERVER_FILE="$SERVER_FILE" \
    SHAMAN_TEST_EVENT_LOG="$EVENT_LOG" \
    SHAMAN_TEST_APP_PID="$APP_PID" \
    run_with_tty "y"
  )
  assert_contains "$out" "Shaman is running." "Linux running prompt shown"
  assert_not_contains "$out" "Install the desktop app as well?" "Linux running upgrade does not ask desktop question"
  assert_contains "$out" "Open Shaman again" "Linux running upgrade tells user to open Shaman again"
  assert_eq "shaman 0.2.0" "$("$c/bin/shaman" --version)" "Linux running upgrade updates shaman"
  assert_eq "shaman-desktop 0.2.0" "$("$c/bin/shaman-desktop")" "Linux running upgrade updates app"
  [ ! -f "$SERVER_FILE" ] || fail_test "Linux running upgrade must stop Server"
  if kill -0 "$APP_PID" 2> /dev/null; then
    fail_test "Linux running upgrade must terminate app process"
  fi
  assert_eq "server-stop:app-already-gone" "$(cat "$EVENT_LOG")" "Linux quits app BEFORE stopping Server"
  pass "Linux upgrade under running window + Server quits app first, stops Server, upgrades, and says to open again"
fi

# ---------------------------------------------------------------------------
# 4. Linux arch, glibc floor, and musl/Alpine preflight tests (before download)
# ---------------------------------------------------------------------------

assert_preflight_refuses() {
  local name=$1 arch=$2 getconf_out=$3 ldd_out=$4 expected_a=$5 expected_b=$6
  local c stub_dir curl_marker out
  c=$(new_case "preflight-$name")
  stub_dir="$c/stubs"
  curl_marker="$c/curl-was-called"
  make_linux_preflight_stubs "$stub_dir" "$arch" "$getconf_out" "$ldd_out"
  cat > "$stub_dir/curl" <<EOF
#!/usr/bin/env bash
touch '$curl_marker'
exit 99
EOF
  chmod 755 "$stub_dir/curl"

  if out=$(
    HOME="$c/home" \
    PATH="$stub_dir:$c/bin:$PATH" \
    SHAMAN_RELEASES_URL="http://127.0.0.1:1/never-called" \
    SHAMAN_INSTALL_DIR="$c/bin" \
    XDG_DATA_HOME="$c/xdg" \
    SHAMAN_VERSION=v0.1.0 \
    SHAMAN_DESKTOP=0 \
    run_no_tty
  ); then
    fail_test "preflight ($name) must fail"
  else
    assert_contains "$out" "$expected_a" "preflight ($name) names $expected_a"
    assert_contains "$out" "$expected_b" "preflight ($name) names $expected_b"
    if [ -e "$curl_marker" ]; then
      fail_test "preflight ($name) must refuse BEFORE calling curl"
    else
      pass "preflight ($name) refuses before downloading"
    fi
  fi
}

# 4a. x86_64 glibc < 2.34 (getconf and ldd fallback)
assert_preflight_refuses "x86_64-glibc-2.31" "x86_64" "glibc 2.31" "ldd (Ubuntu GLIBC 2.31-0ubuntu9.16) 2.31" "glibc 2.31" "glibc >= 2.34"
assert_preflight_refuses "x86_64-glibc-2.33-ldd" "x86_64" "__FAIL__" "ldd (GNU libc) 2.33" "glibc 2.33" "Ubuntu 22.04+"

# 4b. aarch64 glibc < 2.39 (including 2.35 which passes x86_64 but fails aarch64!)
assert_preflight_refuses "aarch64-glibc-2.35" "aarch64" "glibc 2.35" "ldd (Ubuntu GLIBC 2.35-0ubuntu3.8) 2.35" "glibc 2.35" "glibc >= 2.39"
assert_preflight_refuses "aarch64-glibc-2.38-ldd" "aarch64" "__FAIL__" "ldd (GNU libc) 2.38" "glibc 2.38" "Ubuntu 24.04+"

# 4c. musl / Alpine on x86_64 and aarch64
assert_preflight_refuses "musl-alpine-x86_64" "x86_64" "__FAIL__" 'musl libc (x86_64)\nVersion 1.2.5' "musl 1.2.5" "glibc >= 2.34"
assert_preflight_refuses "musl-alpine-aarch64" "aarch64" "__FAIL__" 'musl libc (aarch64)\nVersion 1.2.5' "musl 1.2.5" "glibc >= 2.39"

# 4d. Unsupported Linux architecture
assert_preflight_refuses "unsupported-arch" "armv7l" "glibc 2.39" "ldd (GNU libc) 2.39" "armv7l Linux is not supported" "glibc >= 2.34"

# 4e. Exact floors are accepted (x86_64 glibc 2.34 via getconf, x86_64 glibc 2.35 via ldd fallback, aarch64 glibc 2.39)
c=$(new_case preflight-x86_64-2.34-ok)
make_linux_preflight_stubs "$c/stubs" "x86_64" "glibc 2.34" "ldd (GNU libc) 2.34"
HOME="$c/home" \
  PATH="$c/stubs:$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "x86_64 glibc 2.34 floor installs cleanly"
pass "preflight accepts x86_64 glibc 2.34 floor"

c=$(new_case preflight-x86_64-2.35-ldd-ok)
make_linux_preflight_stubs "$c/stubs" "x86_64" "__FAIL__" "ldd (Ubuntu GLIBC 2.35-0ubuntu3.8) 2.35"
HOME="$c/home" \
  PATH="$c/stubs:$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "x86_64 glibc 2.35 via ldd fallback installs cleanly"
pass "preflight accepts x86_64 glibc 2.35 via ldd fallback when getconf is unavailable"

c=$(new_case preflight-aarch64-2.39-ok)
make_linux_preflight_stubs "$c/stubs" "aarch64" "glibc 2.39" "ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39"
HOME="$c/home" \
  PATH="$c/stubs:$c/bin:$PATH" \
  SHAMAN_RELEASES_URL="$RELEASES_URL" \
  SHAMAN_INSTALL_DIR="$c/bin" \
  XDG_DATA_HOME="$c/xdg" \
  SHAMAN_VERSION=v0.1.0 \
  SHAMAN_DESKTOP=0 \
  run_no_tty > /dev/null
assert_eq "shaman 0.1.0" "$("$c/bin/shaman" --version)" "aarch64 glibc 2.39 floor installs cleanly"
pass "preflight accepts aarch64 glibc 2.39 floor"

printf '\nSummary: %d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
