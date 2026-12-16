#!/usr/bin/env bash
# Runs pnpm/WXT builds for `extension/` inside a least-privilege Bubblewrap (`bwrap`) sandbox.
# Host home directories, SSH/cloud keys, browser profiles, and Rust crates stay unmounted.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
EXT_DIR="$REPO_ROOT/extension"

usage() {
  cat <<'EOF'
Usage: ./scripts/bwrap-pnpm.sh [OPTIONS] <pnpm-args...>

Runs pnpm inside a Bubblewrap (bwrap) sandbox exposing ONLY `extension/` and
a dedicated pnpm store/cache. Host `$HOME`, `~/.ssh`, `~/.aws`, browser profiles,
and `../crates` are completely unmounted, and `--clearenv` strips host env vars.

Commands execute with working directory `/work/extension`, so any paths passed
to pnpm or `dlx` tools must be relative to `extension/` (for example
`.output/firefox-mv3`, not `extension/.output/firefox-mv3`). `dlx` uses a
dedicated writable store (`dlx-store`) isolated from the audited project store.

Options:
  --net         Allow network access (overrides offline default for build commands)
  --no-net      Disable network via `--unshare-net` (overrides online default)
  --rw-store    Mount the pnpm content-addressable store read-write
  --self-test   Verify sandbox isolation (filesystem, env, network, workspace scope)
  -h, --help    Show this help message

Examples:
  ./scripts/bwrap-pnpm.sh install
  ./scripts/bwrap-pnpm.sh install --frozen-lockfile
  ./scripts/bwrap-pnpm.sh run typecheck
  ./scripts/bwrap-pnpm.sh run build
  ./scripts/bwrap-pnpm.sh run build:firefox
  ./scripts/bwrap-pnpm.sh audit --prod
  ./scripts/bwrap-pnpm.sh audit deprecations
  ./scripts/bwrap-pnpm.sh outdated
  ./scripts/bwrap-pnpm.sh dlx web-ext lint --source-dir=.output/firefox-mv3 --warnings-as-errors
EOF
}

if [ ! -d "$EXT_DIR" ]; then
  echo "error: expected extension directory at '$EXT_DIR'" >&2
  exit 1
fi

NET_OVERRIDE=""
RW_STORE_OVERRIDE=""
SELF_TEST=0
PNPM_ARGS=()

while [ "$#" -gt 0 ]; do
  case "$1" in
    --net)
      NET_OVERRIDE=1
      shift
      ;;
    --no-net)
      NET_OVERRIDE=0
      shift
      ;;
    --rw-store)
      RW_STORE_OVERRIDE=1
      shift
      ;;
    --self-test)
      SELF_TEST=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      PNPM_ARGS+=("$@")
      break
      ;;
    *)
      PNPM_ARGS+=("$1")
      shift
      ;;
  esac
done

if [ "$SELF_TEST" -eq 0 ] && [ "${#PNPM_ARGS[@]}" -eq 0 ]; then
  usage >&2
  exit 2
fi

SUBCMD="${PNPM_ARGS[0]:-}"
ARG2="${PNPM_ARGS[1]:-}"
ARG3="${PNPM_ARGS[2]:-}"

if [ "$SUBCMD" = "build:wasm" ] || { [ "$SUBCMD" = "run" ] && [ "$ARG2" = "build:wasm" ]; }; then
  cat >&2 <<'EOF'
error: `build:wasm` compiles `crates/sambig2-pdf-wasm` with Rust/wasm-pack and must run natively outside this Node sandbox:
  wasm-pack build crates/sambig2-pdf-wasm --target web --profile wasm-release --no-opt --no-gitignore --out-dir ../../extension/src/wasm
Keeping Rust crates and `~/.cargo` outside `bwrap-pnpm.sh` ensures Node build plugins cannot read Rust source or Cargo credentials.
EOF
  exit 2
fi

if [ "$SUBCMD" = "dlx" ] && [[ "$ARG2" == "web-ext" || "$ARG2" == web-ext@* ]] && [ "$ARG3" = "run" ]; then
  cat >&2 <<'EOF'
error: `web-ext run` launches a GUI browser session and is intentionally blocked inside this headless build/lint sandbox.
Keep `install`, `build`, `build:firefox`, and `dlx web-ext lint --source-dir=.output/firefox-mv3` inside `./scripts/bwrap-pnpm.sh`, then test the static bundle on the host using either option:
1. Safest (zero Node execution on host):
     Firefox: open `about:debugging#/runtime/this-firefox` -> Load Temporary Add-on -> `extension/.output/firefox-mv3/manifest.json`
     Chrome/Chromium: open `chrome://extensions` -> enable Developer mode -> Load unpacked -> `extension/.output/chrome-mv3/`
2. Live-reload runner outside bwrap (against the already-built static directory):
     pnpm dlx web-ext@latest run --source-dir=extension/.output/firefox-mv3/
     pnpm dlx web-ext@latest run -t chromium --source-dir=extension/.output/chrome-mv3/
EOF
  exit 2
fi

for tool in bwrap node pnpm; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: required tool '$tool' was not found on PATH" >&2
    exit 1
  fi
done

ALLOW_NET=0
RW_STORE=0
USE_DLX_STORE=0

case "$SUBCMD" in
  install|i|add|update|up|fetch)
    ALLOW_NET=1
    RW_STORE=1
    ;;
  dlx)
    ALLOW_NET=1
    RW_STORE=1
    USE_DLX_STORE=1
    ;;
  store)
    ALLOW_NET=0
    RW_STORE=1
    ;;
  audit|outdated|view)
    ALLOW_NET=1
    RW_STORE=0
    ;;
  *)
    ALLOW_NET=0
    RW_STORE=0
    ;;
esac

if [ -n "$NET_OVERRIDE" ]; then
  ALLOW_NET="$NET_OVERRIDE"
fi
if [ -n "$RW_STORE_OVERRIDE" ]; then
  RW_STORE="$RW_STORE_OVERRIDE"
fi
if [ "$SELF_TEST" -eq 1 ]; then
  ALLOW_NET=0
  RW_STORE=0
  USE_DLX_STORE=0
fi

SANDBOX_BASE="${XDG_CACHE_HOME:-$HOME/.cache}/sambig2-pnpm-sandbox"
SANDBOX_STORE="$SANDBOX_BASE/store"
SANDBOX_DLX_STORE="$SANDBOX_BASE/dlx-store"
SANDBOX_CACHE="$SANDBOX_BASE/cache"
mkdir -p "$SANDBOX_STORE" "$SANDBOX_DLX_STORE" "$SANDBOX_CACHE"

BWRAP_ARGS=(
  --tmpfs /
  --ro-bind /usr /usr
  --symlink usr/bin /bin
  --symlink usr/sbin /sbin
  --symlink usr/lib /lib
  --symlink usr/lib64 /lib64
  --proc /proc
  --dev /dev
  --tmpfs /tmp
  --tmpfs /run
  --tmpfs /sandbox-home
  --dir /opt
  --dir /etc
  --dir /work
  --unshare-pid
  --unshare-ipc
  --unshare-uts
  --unshare-cgroup-try
  --die-with-parent
  --new-session
  --clearenv
)

for etc_item in \
  /etc/ld.so.cache \
  /etc/ld.so.conf \
  /etc/ld.so.conf.d \
  /etc/alternatives \
  /etc/localtime \
  /etc/nsswitch.conf \
  /etc/hosts
do
  if [ -e "$etc_item" ]; then
    BWRAP_ARGS+=(--ro-bind "$etc_item" "$etc_item")
  fi
done

if [ "$ALLOW_NET" -eq 1 ]; then
  for tls_item in /etc/ssl /etc/pki/ca-trust /etc/pki/tls /etc/crypto-policies; do
    if [ -e "$tls_item" ]; then
      BWRAP_ARGS+=(--ro-bind "$tls_item" "$tls_item")
    fi
  done
  if [ -e /etc/resolv.conf ]; then
    RESOLV_REAL="$(readlink -f /etc/resolv.conf)"
    BWRAP_ARGS+=(--ro-bind "$RESOLV_REAL" /etc/resolv.conf)
  fi
  for proxy_var in http_proxy https_proxy no_proxy all_proxy HTTP_PROXY HTTPS_PROXY NO_PROXY ALL_PROXY; do
    if [ -n "${!proxy_var:-}" ]; then
      BWRAP_ARGS+=(--setenv "$proxy_var" "${!proxy_var}")
    fi
  done
else
  BWRAP_ARGS+=(--unshare-net)
fi

PATH_VAL="/opt/pnpm-bin:/usr/bin:/bin"
NODE_REAL="$(readlink -f "$(command -v node)")"
case "$NODE_REAL" in
  /usr/*)
    ;;
  *)
    NODE_DIR="$(dirname "$NODE_REAL")"
    BWRAP_ARGS+=(--ro-bind "$NODE_DIR" /opt/node-bin)
    PATH_VAL="/opt/node-bin:$PATH_VAL"
    ;;
esac

PNPM_REAL="$(readlink -f "$(command -v pnpm)")"
case "$PNPM_REAL" in
  /usr/*)
    PNPM_CMD=("$PNPM_REAL")
    ;;
  */bin/pnpm.cjs)
    PNPM_PKG_DIR="$(dirname "$(dirname "$PNPM_REAL")")"
    BWRAP_ARGS+=(--ro-bind "$PNPM_PKG_DIR" /opt/pnpm-pkg)
    PNPM_CMD=(node /opt/pnpm-pkg/bin/pnpm.cjs)
    ;;
  *)
    BWRAP_ARGS+=(--dir /opt/pnpm-bin --ro-bind "$PNPM_REAL" /opt/pnpm-bin/pnpm)
    PNPM_CMD=(/opt/pnpm-bin/pnpm)
    ;;
esac

BWRAP_ARGS+=(
  --dir /sandbox-home/.local
  --dir /sandbox-home/.local/share
  --dir /sandbox-home/.local/share/pnpm
)

HOST_STORE="$SANDBOX_STORE"
if [ "$USE_DLX_STORE" -eq 1 ]; then
  HOST_STORE="$SANDBOX_DLX_STORE"
fi

if [ "$RW_STORE" -eq 1 ]; then
  BWRAP_ARGS+=(--bind "$HOST_STORE" /sandbox-home/.local/share/pnpm/store)
else
  BWRAP_ARGS+=(--ro-bind "$HOST_STORE" /sandbox-home/.local/share/pnpm/store)
fi

if [ "$ALLOW_NET" -eq 1 ]; then
  BWRAP_ARGS+=(--bind "$SANDBOX_CACHE" /sandbox-home/.cache)
else
  BWRAP_ARGS+=(--tmpfs /sandbox-home/.cache)
fi

BWRAP_ARGS+=(
  --bind "$EXT_DIR" /work/extension
  --chdir /work/extension
  --setenv HOME /sandbox-home
  --setenv XDG_CACHE_HOME /sandbox-home/.cache
  --setenv XDG_DATA_HOME /sandbox-home/.local/share
  --setenv XDG_CONFIG_HOME /sandbox-home/.config
  --setenv XDG_STATE_HOME /sandbox-home/.local/state
  --setenv TMPDIR /tmp
  --setenv LANG C.UTF-8
  --setenv TERM "${TERM:-xterm-256color}"
  --setenv PATH "$PATH_VAL"
  --setenv npm_config_store_dir /sandbox-home/.local/share/pnpm/store
  --setenv pnpm_config_store_dir /sandbox-home/.local/share/pnpm/store
  --setenv pnpm_config_manage_package_manager_versions false
  --setenv PNPM_HOME /sandbox-home/.local/share/pnpm
  --setenv PNPM_DISABLE_SELF_UPDATE_CHECK true
)

if [ "$SELF_TEST" -eq 1 ]; then
  export AWS_SECRET_ACCESS_KEY="should-not-leak"
  bwrap "${BWRAP_ARGS[@]}" -- "${PNPM_CMD[@]}" --version >/dev/null
  bwrap "${BWRAP_ARGS[@]}" -- node -e '
    const assert = require("node:assert/strict");
    const fs = require("node:fs");
    const net = require("node:net");
    const hostHome = process.argv[1];
    assert.equal(process.env.AWS_SECRET_ACCESS_KEY, undefined, "host secret env leaked");
    assert.equal(process.env.HOME, "/sandbox-home");
    for (const p of [
      hostHome,
      hostHome + "/.ssh",
      hostHome + "/.aws",
      hostHome + "/.mozilla",
      hostHome + "/.config/google-chrome",
      "/work/Cargo.toml",
      "/work/crates",
    ]) {
      assert.equal(fs.existsSync(p), false, "host path unexpectedly visible: " + p);
    }
    assert.equal(fs.existsSync("/work/extension/package.json"), true, "extension/package.json missing");
    const sock = net.createConnection({ host: "1.1.1.1", port: 443, timeout: 1500 });
    sock.on("connect", () => {
      console.error("error: outbound TCP succeeded inside offline sandbox");
      process.exit(1);
    });
    sock.on("error", () => {
      console.log("[bwrap-self-test] isolation verified: host home, secrets, crates, and network blocked");
      process.exit(0);
    });
    sock.on("timeout", () => {
      console.error("error: expected immediate ENETUNREACH inside --unshare-net");
      process.exit(1);
    });
  ' "$HOME"
  exit 0
fi

exec bwrap "${BWRAP_ARGS[@]}" -- "${PNPM_CMD[@]}" "${PNPM_ARGS[@]}"
