"""Change the workspace release number without editing individual packages."""

from pathlib import Path
import re
import sys


if len(sys.argv) != 2 or not re.fullmatch(r"(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}", sys.argv[1]):
    raise SystemExit("Usage: just bump X.Y.Z")
manifest = Path("Cargo.toml")
updated, count = re.subn(
    r'^version = "[^"]+"$', f'version = "{sys.argv[1]}"', manifest.read_text(), flags=re.M
)
if count != 1:
    raise SystemExit("Expected one workspace version in Cargo.toml")
manifest.write_text(updated)
