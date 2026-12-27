#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <version>  (e.g. 0.3.0 or 0.3.0-rc.1)" >&2
  exit 2
fi

VERSION="$1"
if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]]; then
  echo "Invalid SemVer version: $VERSION" >&2
  exit 2
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_TOML="$ROOT/Cargo.toml"

python3 - "$CARGO_TOML" "$VERSION" <<'PY'
import re, sys
from pathlib import Path

path = Path(sys.argv[1])
version = sys.argv[2]
text = path.read_text(encoding="utf-8")
updated, count = re.subn(
    r'(?m)^(version\s*=\s*")[^"]+(")',
    rf"\g<1>{version}\g<2>",
    text,
    count=1,
)
if count != 1:
    raise SystemExit("Could not find package version in Cargo.toml")
path.write_text(updated, encoding="utf-8")
PY

echo "Updated Cargo.toml -> $VERSION"
if command -v cargo >/dev/null 2>&1; then
  (cd "$ROOT" && cargo update -w)
  echo "Updated Cargo.lock"
fi

cat <<EOF

Next steps:
  1. Update CHANGELOG.md
  2. git add Cargo.toml Cargo.lock CHANGELOG.md
  3. git commit -m "chore(release): v$VERSION"
  4. git tag -a "v$VERSION" -m "v$VERSION"
  5. git push origin main "v$VERSION"
EOF
