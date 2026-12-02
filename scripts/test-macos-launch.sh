#!/usr/bin/env bash
set -euo pipefail

# Live macOS LaunchServices + Account Isolation E2E Test (100% safe — NEVER closes or touches real Antigravity).
# Uses a temporary mock `.app` bundle + isolated `AGSWITCH_DATA_DIR` to verify:
#   1. `OsProcessAdapter::launch_spec` launches via `/usr/bin/open -n -a` -> `PPID=1` (macOS TCC Microphone/Camera fix)
#   2. Each isolated account receives its own `HOME` and `--user-data-dir` (with zero `SSH_CONNECTION` spoofing)
#   3. Legacy v0.1.2 `<profile>/Library/Keychains -> ~/Library/Keychains` symlinks are automatically unlinked
#   4. Isolated accounts do NOT resolve the primary user's `login.keychain-db` (preventing cross-account login leakage)
#   5. Shell HOME Bridge (.zshenv) restores primary HOME + login.keychain-db for interactive & agent shells
#      while keeping non-interactive Electron probes isolated.

if [ "$(uname -s)" != "Darwin" ]; then
  echo "Skipping macOS LaunchServices test on $(uname -s)"
  exit 0
fi

REAL_HOME="$(dscl . -read "/Users/$(id -un)" NFSHomeDirectory | awk '{print $2}')"
export HOME="$REAL_HOME"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TMP_DIR="$(mktemp -d -t agyswap-macos-launch-XXXXXX)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

CLI="$ROOT_DIR/target/debug/agswitch-cli"
if [ ! -x "$CLI" ]; then
  cargo build -p agswitch-cli
fi

MOCK_APP="$TMP_DIR/MockAntigravity.app"
MOCK_BIN="$MOCK_APP/Contents/MacOS/Antigravity"
REPORT_FILE="$TMP_DIR/launch-report.txt"
DATA_DIR="$TMP_DIR/data"

mkdir -p "$MOCK_APP/Contents/MacOS" "$DATA_DIR"
cat > "$MOCK_APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>Antigravity</string>
  <key>CFBundleIdentifier</key><string>dev.kjaiml.agyswap.mockantigravity</string>
  <key>CFBundleName</key><string>MockAntigravity</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST

cat > "$MOCK_BIN" <<SH
#!/bin/sh
{
  echo "PPID=\$PPID"
  echo "HOME=\$HOME"
  echo "ZDOTDIR=\${ZDOTDIR:-}"
  echo "SSH_CONNECTION=\$SSH_CONNECTION"
  echo "ANTIGRAVITY_AGENT=\${ANTIGRAVITY_AGENT:-}"
  echo "XDG_CONFIG_HOME=\$XDG_CONFIG_HOME"
  echo "ARGC=\$#"
  for a in "\$@"; do
    echo "ARG=\$a"
  done
  if [ -L "\$HOME/Library/Keychains" ] || [ -e "\$HOME/Library/Keychains" ]; then
    echo "HAS_KEYCHAINS_ENTRY=1"
  else
    echo "HAS_KEYCHAINS_ENTRY=0"
  fi
  KC_OUT="\$(security default-keychain 2>&1 || true)"
  echo "DEFAULT_KEYCHAIN=\$KC_OUT"
} > "$REPORT_FILE"
SH
chmod +x "$MOCK_BIN"

wait_for_report() {
  local tries=0
  while [ ! -s "$REPORT_FILE" ] && [ "$tries" -lt 60 ]; do
    sleep 0.05
    tries=$((tries + 1))
  done
  if [ ! -s "$REPORT_FILE" ]; then
    echo "FAIL: MockAntigravity.app did not write $REPORT_FILE within 3s"
    exit 1
  fi
}

assert_line() {
  local expected="$1"
  if ! grep -Fq "$expected" "$REPORT_FILE"; then
    echo "FAIL: expected report to contain: $expected"
    echo "--- actual report ---"
    cat "$REPORT_FILE"
    exit 1
  fi
}

export AGSWITCH_DATA_DIR="$DATA_DIR"
export AGSWITCH_ANTIGRAVITY_BIN="$MOCK_BIN"

echo "==> [1/3] Add two isolated mock profiles (Acc Two, Acc Three)"
"$CLI" add "Acc Two" --subtitle "acc2@example.com" --tier pro
"$CLI" add "Acc Three" --subtitle "acc3@example.com" --tier pro

ACC2_ROOT="$DATA_DIR/Profiles/Acc Two"
ACC3_ROOT="$DATA_DIR/Profiles/Acc Three"

# Simulate legacy v0.1.2 symlink pointing to the user's real ~/Library/Keychains
mkdir -p "$ACC2_ROOT/Library"
ln -s "$HOME/Library/Keychains" "$ACC2_ROOT/Library/Keychains"
[ -L "$ACC2_ROOT/Library/Keychains" ]

echo "==> [2/4] Open 'acc-two' via LaunchServices (even with inherited ZDOTDIR + ANTIGRAVITY_AGENT) and verify clean isolation"
rm -f "$REPORT_FILE"
ZDOTDIR="$REAL_HOME" AGSWITCH_PROFILE_HOME="/tmp/stale-profile" ANTIGRAVITY_AGENT=1 "$CLI" open acc-two
wait_for_report
cat "$REPORT_FILE"

assert_line "PPID=1"
assert_line "HOME=$ACC2_ROOT"
assert_line "ZDOTDIR=$ACC2_ROOT"
assert_line "ANTIGRAVITY_AGENT="
if grep -Fq "ANTIGRAVITY_AGENT=1" "$REPORT_FILE"; then
  echo "FAIL: spawned Antigravity leaked inherited ANTIGRAVITY_AGENT=1!"
  exit 1
fi
assert_line "SSH_CONNECTION="
if grep -Fq "SSH_CONNECTION=127.0.0.1" "$REPORT_FILE"; then
  echo "FAIL: macOS isolated profile must NOT spoof SSH_CONNECTION!"
  exit 1
fi
assert_line "ARG=--user-data-dir=$ACC2_ROOT/UserData"
assert_line "HAS_KEYCHAINS_ENTRY=0"
if grep -Fq "login.keychain-db" "$REPORT_FILE"; then
  echo "FAIL: isolated profile must NOT resolve primary login.keychain-db!"
  exit 1
fi
if [ -L "$ACC2_ROOT/Library/Keychains" ] || [ -e "$ACC2_ROOT/Library/Keychains" ]; then
  echo "FAIL: legacy v0.1.2 Library/Keychains symlink was not unlinked!"
  exit 1
fi
# Rule R1 check: primary user's real ~/Library/Keychains must still exist untouched
[ -d "$HOME/Library/Keychains" ]

echo "==> [3/4] Open 'acc-three' alongside and verify distinct isolated HOME & UserData"
rm -f "$REPORT_FILE"
"$CLI" open acc-three
wait_for_report
cat "$REPORT_FILE"

assert_line "PPID=1"
assert_line "HOME=$ACC3_ROOT"
assert_line "ARG=--user-data-dir=$ACC3_ROOT/UserData"
assert_line "HAS_KEYCHAINS_ENTRY=0"

echo "==> [4/4] Verify Shell HOME Bridge (.zshenv): non-interactive isolated vs interactive/agent restored"
[ -f "$ACC2_ROOT/.zshenv" ]
[ -f "$ACC2_ROOT/.bash_profile" ]
[ -f "$ACC2_ROOT/.bashrc" ]

# 4a. Electron startup `zsh -ilc` env probe (BOTH piped AND PTY with -c, even if ANTIGRAVITY_AGENT=1)
#     MUST keep isolated profile HOME so Electron NEVER overwrites its own process.env.HOME!
PROBE_HOME="$(env -i PATH="/usr/bin:/bin" HOME="$ACC2_ROOT" ZDOTDIR="$ACC2_ROOT" ANTIGRAVITY_AGENT=1 /bin/zsh -ilc 'printf "%s" "$HOME"' </dev/null 2>/dev/null)"
if [ "$PROBE_HOME" != "$ACC2_ROOT" ]; then
  echo "FAIL: piped zsh -ilc probe leaked HOME='$PROBE_HOME' (expected '$ACC2_ROOT')"
  exit 1
fi

PTY_PROBE_OUT="$(python3 - "$ACC2_ROOT" <<'PY'
import os, pty, select, subprocess, sys
acc = sys.argv[1]
env = {"PATH": "/usr/bin:/bin", "HOME": acc, "ZDOTDIR": acc, "ANTIGRAVITY_AGENT": "1"}
master, slave = pty.openpty()
proc = subprocess.Popen(["/bin/zsh", "-ilc", 'printf "PTY_PROBE_HOME=%s\\n" "$HOME"'], env=env, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
os.close(slave)
out = b""
while True:
    r, _, _ = select.select([master], [], [], 2.0)
    if not r:
        break
    try:
        chunk = os.read(master, 4096)
        if not chunk:
            break
        out += chunk
    except OSError:
        break
os.close(master)
proc.wait()
print(out.decode("utf-8", errors="ignore"))
PY
)"
echo "$PTY_PROBE_OUT" | grep -Fq "PTY_PROBE_HOME=$ACC2_ROOT" || { echo "FAIL: PTY zsh -ilc probe leaked HOME!"; echo "$PTY_PROBE_OUT"; exit 1; }

# 4b. Real PTY interactive terminal inside Antigravity (`/bin/zsh -l`, NO -c, reading commands from PTY stdin)
#     MUST restore primary HOME + unset ZDOTDIR + real macOS Keychain
INTERACTIVE_OUT="$(python3 - "$ACC2_ROOT" <<'PY'
import os, pty, select, subprocess, sys, time
acc = sys.argv[1]
env = {"PATH": "/usr/bin:/bin", "HOME": acc, "ZDOTDIR": acc, "XDG_CONFIG_HOME": f"{acc}/.config"}
master, slave = pty.openpty()
proc = subprocess.Popen(["/bin/zsh", "-l"], env=env, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
os.close(slave)
time.sleep(0.25)
cmd = b'echo "HOME=$HOME"; echo "ZDOTDIR=${ZDOTDIR:-<unset>}"; echo "XDG=$XDG_CONFIG_HOME"; echo "BRIDGE=$AGSWITCH_PROFILE_HOME"; echo "KC=$(security default-keychain 2>&1)"; exit\n'
os.write(master, cmd)
out = b""
deadline = time.time() + 4.0
while time.time() < deadline:
    r, _, _ = select.select([master], [], [], 0.3)
    if not r:
        if proc.poll() is not None:
            break
        continue
    try:
        chunk = os.read(master, 4096)
        if not chunk:
            break
        out += chunk
    except OSError:
        break
os.close(master)
proc.wait(timeout=3)
print(out.decode("utf-8", errors="ignore"))
PY
)"
echo "$INTERACTIVE_OUT" | grep -Fq "HOME=$REAL_HOME" || { echo "FAIL: PTY interactive zsh did not restore HOME"; echo "$INTERACTIVE_OUT"; exit 1; }
echo "$INTERACTIVE_OUT" | grep -Fq "ZDOTDIR=<unset>" || { echo "FAIL: PTY interactive zsh did not unset ZDOTDIR"; echo "$INTERACTIVE_OUT"; exit 1; }
echo "$INTERACTIVE_OUT" | grep -Fq "XDG=$REAL_HOME/.config" || { echo "FAIL: PTY interactive zsh did not restore XDG_CONFIG_HOME"; echo "$INTERACTIVE_OUT"; exit 1; }
echo "$INTERACTIVE_OUT" | grep -Fq "BRIDGE=$ACC2_ROOT" || { echo "FAIL: PTY interactive zsh missing AGSWITCH_PROFILE_HOME"; echo "$INTERACTIVE_OUT"; exit 1; }
echo "$INTERACTIVE_OUT" | grep -Fq "login.keychain-db" || { echo "FAIL: PTY interactive zsh did not resolve login.keychain-db"; echo "$INTERACTIVE_OUT"; exit 1; }

# 4c. Agent command shell (ANTIGRAVITY_AGENT=1) MUST also restore primary HOME + real macOS Keychain
AGENT_OUT="$(env -i PATH="/usr/bin:/bin" HOME="$ACC2_ROOT" ZDOTDIR="$ACC2_ROOT" XDG_CONFIG_HOME="$ACC2_ROOT/.config" ANTIGRAVITY_AGENT=1 /bin/zsh -c 'echo "HOME=$HOME"; echo "ZDOTDIR=${ZDOTDIR:-<unset>}"; echo "KC=$(security default-keychain 2>&1)"')"
echo "$AGENT_OUT" | grep -Fq "HOME=$REAL_HOME" || { echo "FAIL: agent zsh did not restore HOME"; echo "$AGENT_OUT"; exit 1; }
echo "$AGENT_OUT" | grep -Fq "ZDOTDIR=<unset>" || { echo "FAIL: agent zsh did not unset ZDOTDIR"; echo "$AGENT_OUT"; exit 1; }
echo "$AGENT_OUT" | grep -Fq "login.keychain-db" || { echo "FAIL: agent zsh did not resolve login.keychain-db"; echo "$AGENT_OUT"; exit 1; }

echo ""
echo "PASS: macOS LaunchServices (PPID=1) + isolated account Keychain separation + Shell HOME Bridge verified!"
