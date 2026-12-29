# Shared by the Bash packaging entry points. Each run owns just its staging directory.
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
APP_ID=io.github.septentrace.remotesend
DIST=${REMOTESEND_DIST:-"$ROOT/app/dist"}
mkdir -p "$DIST"
DIST=$(cd "$DIST" && pwd)
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/remotesend.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT

fail() {
  echo "$*" >&2
  exit 1
}

run_flutter() {
  if command -v fvm >/dev/null; then
    fvm flutter "$@"
  elif [[ -x "$ROOT/submodules/flutter/bin/flutter" ]]; then
    "$ROOT/submodules/flutter/bin/flutter" "$@"
  else
    flutter "$@"
  fi
}

check_version() {
  [[ "$1" =~ ^[0-9]+[.][0-9]+[.][0-9]+([+-][A-Za-z0-9.-]+)?$ ]] || fail "Unexpected version: $1"
}

publish_artifact() {
  local name
  name=$(basename "$1")
  mv -f "$1" "$DIST/$name"
  (
    cd "$DIST"
    if command -v shasum >/dev/null; then
      shasum -a 256 "$name" > "$name.sha256"
    else
      sha256sum "$name" > "$name.sha256"
    fi
    cat "$name.sha256"
  )
  echo "$DIST/$name"
}
